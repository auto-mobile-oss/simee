//! Parameter parsing and result shaping shared by every backend, so a method means the same on
//! iOS and Android.

use std::borrow::Cow;
use std::cell::RefCell;
use std::time::Duration;

use base64::Engine as _;
use emu_proto::vhal;
use serde_json::{Value, json};
use sim_core::form_factor::FormFactor;
use sim_core::frame::Frame;
#[cfg(any(target_os = "macos", test))]
use sim_core::frame::encode_png;
use sim_core::geometry::Point;
use sim_core::gesture::{self, Phase, Sample, ScreenEdge};
use sim_core::hid::{Button, CROWN_UNITS_PER_TICK, Orientation};
use sim_core::indigo::PointerButton;
use sim_core::pencil;
use sim_core::platform::Platform;
use sim_core::pointer::PointerAction;
use sim_core::screenshot::{Format, Shape};
use sim_core::stylus;

pub fn str_param<'a>(p: &'a Value, key: &str) -> Option<&'a str> {
    p.get(key).and_then(Value::as_str)
}

pub fn need_str<'a>(p: &'a Value, key: &str) -> Result<&'a str, String> {
    str_param(p, key).ok_or_else(|| format!("missing string parameter `{key}`"))
}

/// The app a call names: `bundle_id`, else `package`, its Android alias (#802). For what a call
/// says about itself (progress, confirmations); dispatch goes through `package_alias`.
pub fn app_param(p: &Value) -> Option<&str> {
    str_param(p, "bundle_id").or_else(|| str_param(p, "package"))
}

/// `p` with Android's name for an app, `package` (adb's, `dumpsys`'s and the `package` the
/// `mem_*` replies answer with), read as `bundle_id`, the API's one cross-platform name (#802).
/// Both at once is refused, even when they agree. Every Android-bound dispatch applies it.
pub fn package_alias(p: &Value) -> Result<Cow<'_, Value>, String> {
    let Some(package) = p.get("package").filter(|v| !v.is_null()) else {
        return Ok(Cow::Borrowed(p));
    };
    if p.get("bundle_id").is_some_and(|v| !v.is_null()) {
        return Err("give `bundle_id` or `package` (its Android alias), not both".into());
    }
    let mut p = p.clone();
    if let Some(m) = p.as_object_mut() {
        let package = package.clone();
        m.remove("package");
        m.insert("bundle_id".into(), package);
    }
    Ok(Cow::Owned(p))
}

/// An error that asks for `bundle_id`, from an Android call that gave none, with what it means
/// there: the package name (`package` is accepted too), and the key the caller gave instead, if one.
pub fn bundle_id_hint(err: String, p: &Value) -> String {
    if !err.contains("`bundle_id`") || p.get("bundle_id").is_some_and(|v| !v.is_null()) {
        return err;
    }
    let mut hint = "on Android, `bundle_id` is the package name, e.g. com.android.settings; `package` is accepted too".to_owned();
    if let Some(key) = ["app", "package_name", "pkg"].into_iter().find(|k| p.get(*k).is_some()) {
        hint.push_str(&format!("; `{key}` isn't a parameter here"));
    }
    format!("{err} ({hint})")
}

/// The device set a front end chose for this whole process, which a call naming no `set` uses
/// instead of `$SIMEE_IOS_DEVICE_SET` ([`use_device_set`]).
static PROCESS_SET: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Makes `set` (an absolute directory) the iOS device set every call in this process uses when it
/// names none, as if `SIMEE_IOS_DEVICE_SET` named it; for a front end given its own option (the
/// desktop's `SIMEE_SET`), since setting the environment from safe code isn't possible. The first
/// call wins; returns whether this one did.
pub fn use_device_set(set: &str) -> bool {
    PROCESS_SET.set(set.to_owned()).is_ok()
}

/// The iOS device set a call uses (#409): its `set`, else the process's ([`use_device_set`]), else
/// `$SIMEE_IOS_DEVICE_SET`, else `None` (the default set); see [`sim_core::device::device_set`].
pub fn device_set(p: &Value) -> Result<Option<String>, String> {
    let env = PROCESS_SET.get().cloned().or_else(|| std::env::var(sim_core::device::DEVICE_SET_ENV).ok());
    device_set_with(p, env.as_deref())
}

/// [`device_set`] with `env` as the environment's set.
pub fn device_set_with(p: &Value, env: Option<&str>) -> Result<Option<String>, String> {
    let param = match p.get("set") {
        None | Some(Value::Null) => None,
        Some(Value::String(set)) => Some(set.as_str()),
        Some(other) => return Err(format!("set must be a device set's directory (a string), not {other}")),
    };
    Ok(sim_core::device::device_set(param, env)?.map(|set| real_dir(&set)))
}

/// `dir` (absolute and plain) with symlinks resolved, so one set has one name whatever it was
/// called (`/tmp/s` is `/private/tmp/s` on macOS): its deepest existing ancestor's real path, then
/// the parts not made yet.
fn real_dir(dir: &str) -> String {
    let path = std::path::Path::new(dir);
    for base in path.ancestors() {
        if let Ok(real) = base.canonicalize() {
            let rest = path.strip_prefix(base).unwrap_or(std::path::Path::new(""));
            let real = if rest.as_os_str().is_empty() { real } else { real.join(rest) };
            return real.display().to_string();
        }
    }
    dir.to_owned()
}

pub fn need_f64(p: &Value, key: &str) -> Result<f64, String> {
    p.get(key).and_then(Value::as_f64).ok_or_else(|| format!("missing number parameter `{key}`"))
}

pub fn opt_u64(p: &Value, key: &str) -> Option<u64> {
    p.get(key).and_then(Value::as_u64)
}

/// `audio_volume`'s `level`: a whole number from 0 to 100 (more is 100). Absent is "missing"; a
/// value that isn't a whole number is "invalid", with what the parameter takes.
pub fn volume_level(p: &Value) -> Result<u8, String> {
    match p.get("level") {
        None | Some(Value::Null) => Err("missing number parameter `level`".into()),
        Some(v) => {
            let n = v.as_u64().ok_or_else(|| format!("invalid `level`: {v} is not a whole number; it takes 0 to 100"))?;
            u8::try_from(n).ok().filter(|n| *n <= 100).ok_or_else(|| format!("invalid `level`: {n} is out of range; it takes 0 to 100"))
        }
    }
}

/// `boot_many`'s `concurrency`: at least 1; by default a quarter of the host's CPUs, at least 2.
pub fn concurrency(p: &Value) -> Result<usize, String> {
    match opt_u64(p, "concurrency") {
        Some(0) => Err("concurrency must be at least 1".into()),
        Some(k) => Ok(k as usize),
        None => Ok(sim_core::settle::default_concurrency(std::thread::available_parallelism().map_or(4, usize::from))),
    }
}

/// Why `boot_many` boots `at_once` devices at once, for its answer, when `wanted` (what
/// [`concurrency`] gave for `p`) was the most it could: the caller's number, the default, or
/// `held`, what let fewer start.
pub fn concurrency_why(p: &Value, wanted: usize, at_once: usize, held: &str) -> String {
    let from = if opt_u64(p, "concurrency").is_some() {
        "`concurrency` in the call"
    } else {
        "the default, a quarter of the host's CPUs and at least 2"
    };
    if at_once < wanted { format!("{held} allowed no more; {wanted} would be {from}") } else { from.to_owned() }
}

/// An optional boolean: absent or null is `None`, any other type is refused.
pub fn opt_bool(p: &Value, key: &str) -> Result<Option<bool>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(other) => Err(format!("`{key}` must be true or false, not {other}")),
    }
}

// Only iOS methods read this so far.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn need_bool(p: &Value, key: &str) -> Result<bool, String> {
    p.get(key).and_then(Value::as_bool).ok_or_else(|| format!("missing boolean parameter `{key}`"))
}

/// `key {android_keycode}`'s request on Android (#2437), checked before anything runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndroidKey {
    /// Android keycodes in press order: modifiers first.
    pub keys: Vec<u16>,
    pub long_press: bool,
    /// How long to hold the keys: `hold_ms`, or a long press's default; `None` for a tap.
    pub hold: Option<Duration>,
    /// Whether `hold_ms` was given (the stock path then says `--duration`, not `--longpress`).
    pub hold_given: bool,
}

impl AndroidKey {
    /// The result both paths answer: the keys by name and number, and the hold.
    pub fn answer(&self) -> Value {
        let mut out = json!({
            "keys": sim_core::keys::names(&self.keys),
            "keycodes": self.keys,
            "long_press": self.long_press,
        });
        if let Some(h) = self.hold {
            out["hold_ms"] = json!(h.as_millis() as u64);
        }
        out
    }

    /// The stock path's `adb shell` command.
    pub fn stock_command(&self) -> String {
        sim_core::keys::stock_command(&self.keys, self.long_press, self.hold.filter(|_| self.hold_given))
    }
}

/// Reads `android_keycode` (a `KEYCODE_*` name, a number, or a `+`-joined combination),
/// `modifiers` (names, or one `+`-joined string), `long_press` and `hold_ms`. `None` when the call
/// has no `android_keycode` (it presses by HID `usage`); both at once are refused.
pub fn android_key(p: &Value) -> Result<Option<AndroidKey>, String> {
    let code = match p.get("android_keycode") {
        None | Some(Value::Null) => {
            for only in ["modifiers", "long_press"] {
                if p.get(only).is_some_and(|v| !v.is_null()) {
                    return Err(format!("`{only}` goes with `android_keycode` (Android), not `usage`"));
                }
            }
            return Ok(None);
        }
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => {
            n.as_u64().filter(|n| *n <= u64::from(u16::MAX)).ok_or_else(|| format!("android_keycode {n} isn't a keycode"))?.to_string()
        }
        Some(other) => return Err(format!("`android_keycode` must be a KEYCODE_* name or a number, not {other}")),
    };
    if p.get("usage").is_some_and(|v| !v.is_null()) {
        return Err("give `usage` (a HID usage) or `android_keycode`, not both".into());
    }
    let modifiers: Vec<String> = match p.get("modifiers") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(s)) => s.split('+').map(str::to_owned).collect(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().map(str::to_owned).ok_or_else(|| format!("`modifiers` takes names, not {v}")))
            .collect::<Result<_, _>>()?,
        Some(other) => return Err(format!("`modifiers` must be a list of names, not {other}")),
    };
    let modifiers: Vec<&str> = modifiers.iter().map(String::as_str).collect();
    let keys = sim_core::keys::combination(&code, &modifiers)?;
    let long_press = opt_bool(p, "long_press")?.unwrap_or(false);
    let given = match p.get("hold_ms") {
        None | Some(Value::Null) => None,
        Some(v) => Some(Duration::from_millis(v.as_u64().ok_or_else(|| format!("`hold_ms` must be a whole number of ms, not {v}"))?)),
    };
    let hold = sim_core::keys::hold(long_press, given)?;
    Ok(Some(AndroidKey { keys, long_press, hold, hold_given: given.is_some() }))
}

pub fn strings(p: &Value, key: &str) -> Vec<String> {
    p.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default()
}

// Only iOS methods read this so far (Android's exec refuses a value that isn't a string).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn pairs(p: &Value, key: &str) -> Vec<(String, String)> {
    p.get(key)
        .and_then(Value::as_object)
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.to_string(), str::to_owned))).collect())
        .unwrap_or_default()
}

pub fn err<E: ToString>(e: E) -> String {
    e.to_string()
}

/// `network_shape`'s profile: `preset` (else `base`, what the device has now), then each field
/// given over it. iOS shapes all of it; Android refuses what its emulator can't shape first.
pub fn shape_profile(p: &Value, base: sim_netshape::Profile) -> Result<sim_netshape::Profile, String> {
    let mut profile = match str_param(p, "preset") {
        Some(name) => sim_netshape::Profile::preset(name).ok_or_else(|| format!("unknown preset `{name}`"))?,
        None => base,
    };
    // A number that isn't a whole, non-negative one is refused, not ignored.
    let num = |key: &str| -> Result<Option<u64>, String> {
        match p.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v.as_u64().map(Some).ok_or_else(|| format!("`{key}` must be a whole number of 0 or more, not {v}")),
        }
    };
    let num32 = |key: &str| -> Result<Option<u32>, String> {
        num(key)?.map(|v| u32::try_from(v).map_err(|_| format!("`{key}` {v} is out of range"))).transpose()
    };
    if let Some(v) = p.get("offline").and_then(Value::as_bool) {
        profile.offline = v;
    }
    if let Some(v) = num32("latency_ms")? {
        profile.latency_ms = v;
    }
    if let Some(v) = num32("down_kbps")? {
        profile.down_kbps = v;
    }
    if let Some(v) = num32("up_kbps")? {
        profile.up_kbps = v;
    }
    if let Some(v) = num32("loss_pct")? {
        profile.loss_pct = v;
    }
    if let Some(v) = num("port_base")? {
        profile.port_base = u16::try_from(v).map_err(|_| format!("`port_base` {v} is out of range; it takes 0 to 65535"))?;
    }
    if let Some(v) = num("port_count")? {
        profile.port_count = u16::try_from(v).map_err(|_| format!("`port_count` {v} is out of range; it takes 0 to 65535"))?;
    }
    if let Some(rules) = p.get("rules") {
        profile.rules = serde_json::from_value(rules.clone()).map_err(|e| format!("bad rules: {e}"))?;
    }
    profile.check()?;
    Ok(profile)
}

/// iOS `network_shape`'s profile (#4969): [`shape_profile`] for the app `bundle_id` names, or for
/// the whole device without one. What the device has now is kept only when it is for the same; and
/// a profile that shapes nothing is nobody's. Asking for no shaping of an app that has none leaves
/// what another app, or the device, has.
pub fn app_shape_profile(p: &Value, now: sim_netshape::Profile) -> Result<sim_netshape::Profile, String> {
    let app = str_param(p, "bundle_id").map(str::to_owned);
    if let Some(app) = &app
        && (app.is_empty() || !app.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')))
    {
        return Err(format!("`bundle_id` {app:?} isn't a bundle id"));
    }
    let ours = now.bundle_id == app;
    let base = if ours { now.clone() } else { sim_netshape::Profile::default() };
    let mut profile = shape_profile(p, base)?;
    profile.bundle_id = None;
    let fail = network_fail(p)?;
    if fail.is_some() {
        profile.fail = None; // the caller sets the new one
    }
    if profile != sim_netshape::Profile::default() || matches!(fail, Some(Some(_))) {
        profile.bundle_id = app;
    } else if app.is_some() && !ours {
        // Nothing for an app that isn't the one shaped: what is in force stays.
        return Ok(now);
    }
    Ok(profile)
}

/// `network_shape`'s `fail` (#4769): `None` when it isn't given, `Some(None)` for `{kind: "none"}`,
/// which ends the one in force.
pub fn network_fail(p: &Value) -> Result<Option<Option<sim_core::net_fail::Fail>>, String> {
    let Some(v) = p.get("fail").filter(|v| !v.is_null()) else { return Ok(None) };
    if v.get("kind").and_then(Value::as_str) == Some("none") {
        return Ok(Some(None));
    }
    let fail: sim_core::net_fail::Fail = serde_json::from_value(v.clone())
        .map_err(|e| format!("bad `fail`: {e} (it takes kind (refused, dns or none), host, limit and duration_s)"))?;
    fail.check()?;
    Ok(Some(Some(fail)))
}

/// The optional `platform` parameter.
pub fn opt_platform(p: &Value) -> Result<Option<Platform>, String> {
    str_param(p, "platform").map(|v| Platform::parse(v).ok_or_else(|| format!("unknown platform `{v}` (android or ios)"))).transpose()
}

/// The optional `form_factor` parameter.
pub fn opt_form_factor(p: &Value) -> Result<Option<FormFactor>, String> {
    str_param(p, "form_factor")
        .map(|v| {
            FormFactor::parse(v).ok_or_else(|| {
                let names: Vec<&str> = FormFactor::ALL.iter().map(|f| f.as_str()).collect();
                format!("unknown form factor `{v}` ({})", names.join(", "))
            })
        })
        .transpose()
}

/// `tap`: x, y and hold_ms as touch samples in device pixels; without hold_ms the touch is held
/// `default_hold`, which each platform sets (Android 8 ms, iOS 10 ms).
pub fn tap_samples(p: &Value, default_hold: Duration) -> Result<Vec<Sample>, String> {
    let at = Point::new(need_f64(p, "x")?, need_f64(p, "y")?);
    Ok(gesture::tap(at, opt_u64(p, "hold_ms").map_or(default_hold, Duration::from_millis)))
}

/// How often a swipe moves the finger: once a frame of a 60 Hz display.
pub const SWIPE_STEP: Duration = Duration::from_millis(17);

/// `swipe`: x1, y1, x2, y2, duration_ms (default 300) and settle as touch samples.
pub fn swipe_samples(p: &Value) -> Result<Vec<Sample>, String> {
    swipe_samples_every(p, SWIPE_STEP)
}

/// [`swipe_samples`] with a move every `step`: a drag is drawn no more often than the finger moves.
pub fn swipe_samples_every(p: &Value, step: Duration) -> Result<Vec<Sample>, String> {
    let from = Point::new(need_f64(p, "x1")?, need_f64(p, "y1")?);
    let to = Point::new(need_f64(p, "x2")?, need_f64(p, "y2")?);
    let duration = Duration::from_millis(opt_u64(p, "duration_ms").unwrap_or(300));
    let settle = p.get("settle").and_then(Value::as_bool).unwrap_or(false);
    Ok(match swipe_return(p, duration)? {
        Some(back) => gesture::swipe_and_return(from, to, duration, back, step, settle),
        None => gesture::swipe(from, to, duration, step, settle),
    })
}

/// `swipe`'s way back in the same touch (#4781): `return`, with `return_pause_ms` and `return_speed`.
pub fn swipe_return(p: &Value, out: Duration) -> Result<Option<gesture::Return>, String> {
    let (pause, speed) = (opt_number(p, "return_pause_ms")?, opt_number(p, "return_speed")?);
    if opt_bool(p, "return")? != Some(true) {
        return match (pause, speed) {
            (None, None) => Ok(None),
            _ => Err("`return_pause_ms` and `return_speed` are about the way back: give `return: true` too".into()),
        };
    }
    let pause = match pause {
        Some(ms) if ms >= 0.0 => Duration::from_secs_f64(ms.min(1e9) / 1000.0),
        Some(ms) => return Err(format!("`return_pause_ms` is 0 or more, not {ms}")),
        None => gesture::Return::DEFAULT_PAUSE,
    };
    gesture::Return::plan(out, pause, speed.unwrap_or(1.0)).map(Some)
}

/// `scroll`: the point under the finger and how far the content moves, in pixels. `dx` and `dy`
/// default to 0, so a vertical scroll names only `dy` (#1794); a call that moves neither is
/// refused rather than answered with no strokes.
pub fn scroll_params(p: &Value) -> Result<(Point, f64, f64), String> {
    let at = Point::new(need_f64(p, "x")?, need_f64(p, "y")?);
    let (dx, dy) = (opt_number(p, "dx")?.unwrap_or(0.0), opt_number(p, "dy")?.unwrap_or(0.0));
    if dx == 0.0 && dy == 0.0 {
        return Err("scroll: give dx or dy, the pixels to scroll by (dy > 0 scrolls down, dx > 0 right); both are 0".into());
    }
    Ok((at, dx, dy))
}

/// An optional number: absent is `None`, anything but a number is refused.
fn opt_number(p: &Value, key: &str) -> Result<Option<f64>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_f64().map(Some).ok_or_else(|| format!("`{key}` must be a number")),
    }
}

/// An optional whole number (a count, milliseconds): absent is `None`, anything else is refused.
pub fn opt_whole(p: &Value, key: &str) -> Result<Option<u64>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| format!("`{key}` must be a whole number")),
    }
}

/// An optional point from `x` and `y`: both or neither.
fn opt_point(p: &Value) -> Result<Option<Point>, String> {
    match (opt_number(p, "x")?, opt_number(p, "y")?) {
        (Some(x), Some(y)) => Ok(Some(Point::new(x, y))),
        (None, None) => Ok(None),
        _ => Err("give both `x` and `y`, or neither for the screen's center".into()),
    }
}

/// `pinch` (#1176): what [`sim_core::multitouch::plan_pinch`] takes.
pub fn pinch_request(p: &Value) -> Result<sim_core::multitouch::PinchRequest, String> {
    use sim_core::multitouch::{PinchDirection, PinchRequest};
    Ok(PinchRequest {
        center: opt_point(p)?,
        direction: str_param(p, "direction").map(PinchDirection::parse).transpose()?,
        distance_start: opt_number(p, "distance_start")?,
        distance_end: opt_number(p, "distance_end")?,
        scale: opt_number(p, "scale")?,
        rotation_degrees: opt_number(p, "rotation_degrees")?,
        duration_ms: opt_whole(p, "duration_ms")?,
    })
}

/// `multi_touch` (#1176): what [`sim_core::multitouch::plan_multi_touch`] takes.
pub fn multi_touch_request(p: &Value) -> Result<sim_core::multitouch::MultiTouchRequest, String> {
    use sim_core::multitouch::{MultiAction, MultiTouchRequest, SwipeDirection};
    let fingers = opt_whole(p, "fingers")?.map(|n| u32::try_from(n).unwrap_or(u32::MAX));
    Ok(MultiTouchRequest {
        center: opt_point(p)?,
        action: MultiAction::parse(need_str(p, "action")?)?,
        fingers,
        direction: str_param(p, "direction").map(SwipeDirection::parse).transpose()?,
        distance: opt_number(p, "distance")?,
        finger_spacing: opt_number(p, "finger_spacing")?,
        duration_ms: opt_whole(p, "duration_ms")?,
    })
}

/// `drag_path` (#1176): its points (`[{x, y, duration_ms?}]`), `hold_ms` and `release_hold_ms`.
pub fn drag_path_request(p: &Value) -> Result<(Vec<sim_core::multitouch::DragPoint>, u64, u64), String> {
    let list = p.get("points").and_then(Value::as_array).ok_or("missing array parameter `points` ([{x, y, duration_ms?}])")?;
    let points = list
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let num = |k: &str| v.get(k).and_then(Value::as_f64).ok_or_else(|| format!("points[{i}] needs a number `{k}`"));
            let duration_ms = match v.get("duration_ms") {
                None | Some(Value::Null) => None,
                Some(d) => Some(d.as_u64().ok_or_else(|| format!("points[{i}].duration_ms must be a whole number"))?),
            };
            Ok(sim_core::multitouch::DragPoint { at: Point::new(num("x")?, num("y")?), duration_ms })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok((points, opt_whole(p, "hold_ms")?.unwrap_or(0), opt_whole(p, "release_hold_ms")?.unwrap_or(0)))
}

/// `drag_and_drop` (#1176): `from` and `to` (`{x, y}`), `hold_ms`, `duration_ms` and
/// `release_hold_ms`, as [`sim_core::multitouch::plan_drag_and_drop`] takes them.
pub fn drag_and_drop_request(p: &Value) -> Result<sim_core::multitouch::DragAndDropRequest, String> {
    let point = |key: &str| {
        let v = p.get(key).filter(|v| v.is_object()).ok_or_else(|| format!("missing object parameter `{key}` ({{x, y}})"))?;
        let num = |k: &str| v.get(k).and_then(Value::as_f64).ok_or_else(|| format!("`{key}` needs a number `{k}`"));
        Ok::<_, String>(Point::new(num("x")?, num("y")?))
    };
    Ok(sim_core::multitouch::DragAndDropRequest {
        from: point("from")?,
        to: point("to")?,
        hold_ms: opt_whole(p, "hold_ms")?,
        duration_ms: opt_whole(p, "duration_ms")?,
        release_hold_ms: opt_whole(p, "release_hold_ms")?,
    })
}

/// `drag_and_drop`'s answer: each phase's time after the defaults, and the distance dragged.
pub fn drag_and_drop_answer(d: &sim_core::multitouch::DragAndDrop) -> Value {
    json!({"hold_ms": d.hold_ms, "duration_ms": d.duration_ms, "release_hold_ms": d.release_hold_ms, "distance": d.distance})
}

/// `pinch`'s answer: the distances and turn it played, after the planner's defaults and limits.
pub fn pinch_answer(p: &sim_core::multitouch::Pinch) -> Value {
    json!({"distance_start": p.distance_start, "distance_end": p.distance_end, "scale": p.scale(), "rotation_degrees": p.rotation_degrees})
}

/// `multi_touch`'s answer: the fingers and spacing it played, and why a swipe went shorter.
pub fn multi_touch_answer(m: &sim_core::multitouch::MultiTouch) -> Value {
    let mut v = json!({"fingers": m.points.len(), "finger_spacing": m.finger_spacing});
    if let Some(w) = &m.warning {
        v["warning"] = json!(w);
    }
    v
}

/// `touch`: one sample's point and phase.
pub fn touch_sample(p: &Value) -> Result<(Point, Phase), String> {
    let phase = match need_str(p, "phase")? {
        "down" => Phase::Down,
        "move" => Phase::Move,
        "up" => Phase::Up,
        other => return Err(format!("unknown phase `{other}` (down, move, up)")),
    };
    Ok((Point::new(need_f64(p, "x")?, need_f64(p, "y")?), phase))
}

static TOUCHES: sim_core::gesture::TouchTracker = sim_core::gesture::TouchTracker::new();

/// `touch`: refuses an `up` on `device` with no `down` before it (#4207).
pub fn touch_check(device: &str, phase: Phase) -> Result<(), String> {
    TOUCHES.check(device, phase)
}

/// `touch`: notes a sample that reached `device`.
pub fn touch_sent(device: &str, phase: Phase) {
    TOUCHES.record(device, phase);
}

/// `button`: the button and how long to hold it (hold_ms; without it `default_hold`, which each
/// platform sets).
pub fn button(p: &Value, default_hold: Duration) -> Result<(Button, Duration), String> {
    let name = need_str(p, "button")?;
    let button = Button::parse(name).ok_or_else(|| format!("unknown button `{name}`"))?;
    Ok((button, opt_u64(p, "hold_ms").map_or(default_hold, Duration::from_millis)))
}

/// The optional `orientation` parameter.
pub fn opt_orientation(p: &Value) -> Result<Option<Orientation>, String> {
    str_param(p, "orientation")
        .map(|v| {
            Orientation::parse(v).ok_or_else(|| {
                let names: Vec<&str> = Orientation::ALL.iter().map(|o| o.as_str()).collect();
                format!("unknown orientation `{v}` ({})", names.join(", "))
            })
        })
        .transpose()
}

/// iOS `rotate` refuses Android's `lock` and `user_rotation` rather than ignore them (#4207).
pub fn refuse_android_rotate_params(p: &Value) -> Result<(), String> {
    for name in ["lock", "user_rotation"] {
        if p.get(name).is_some_and(|v| !v.is_null()) {
            return Err(format!("`{name}` is Android's: an iOS device turns to the `orientation` it is given"));
        }
    }
    Ok(())
}

/// The screen the optional `display` parameter names: the one in use (`main`, the default), an
/// iPhone Duo's `outer` or `inner` screen, or an iPhone's CarPlay screen (`carplay`).
pub fn display(p: &Value) -> Result<sim_core::duo::Display, String> {
    sim_core::duo::Display::parse(str_param(p, "display"))
}

/// `remote_swipe` (iOS only, so unused where the iOS backend isn't built): a swipe across the Siri Remote's touch surface in `direction`, as samples
/// normalized to the surface (`0..=1`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn remote_swipe_samples(p: &Value) -> Result<Vec<Sample>, String> {
    let (from, to) = match need_str(p, "direction")? {
        "up" => (Point::new(0.5, 0.8), Point::new(0.5, 0.2)),
        "down" => (Point::new(0.5, 0.2), Point::new(0.5, 0.8)),
        "left" => (Point::new(0.8, 0.5), Point::new(0.2, 0.5)),
        "right" => (Point::new(0.2, 0.5), Point::new(0.8, 0.5)),
        other => return Err(format!("unknown direction `{other}` (up, down, left, right)")),
    };
    let duration = Duration::from_millis(opt_u64(p, "duration_ms").unwrap_or(250));
    Ok(gesture::swipe(from, to, duration, Duration::from_millis(17), false))
}

/// `swipe`'s and `touch`'s optional `edge` (iOS): the screen edge the touch comes in from.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn opt_edge(p: &Value) -> Result<Option<ScreenEdge>, String> {
    str_param(p, "edge").map(|v| ScreenEdge::parse(v).ok_or_else(|| format!("unknown edge `{v}` ({})", ScreenEdge::NAMES))).transpose()
}

/// `stylus`'s `points` ([{x, y}]): the points one stroke goes through, instead of `x`, `y` and
/// what goes with them.
fn stroke_points(p: &Value) -> Result<Option<Vec<Point>>, String> {
    let Some(list) = p.get("points").filter(|v| !v.is_null()) else { return Ok(None) };
    if let Some(key) = ["x", "y", "to_x", "to_y", "phase"].iter().find(|k| p.get(**k).is_some_and(|v| !v.is_null())) {
        return Err(format!("`points` is the whole stroke: leave out `{key}`"));
    }
    let list = list.as_array().ok_or("`points` must be an array of {x, y}")?;
    if !stylus::STROKE_POINTS.contains(&list.len()) {
        let (least, most) = (stylus::STROKE_POINTS.start(), stylus::STROKE_POINTS.end());
        return Err(format!("`points` takes {least} to {most} points, got {}", list.len()));
    }
    let num = |i: usize, v: &Value, k: &str| v.get(k).and_then(Value::as_f64).ok_or_else(|| format!("points[{i}] needs a number `{k}`"));
    list.iter().enumerate().map(|(i, v)| Ok(Point::new(num(i, v, "x")?, num(i, v, "y")?))).collect::<Result<Vec<_>, String>>().map(Some)
}

/// What `stylus` asks of an iPad's Apple Pencil, in pixels: a stroke from x, y to to_x, to_y (or
/// through `points`) over duration_ms (300 by default), else one phase at x, y (`tap` by default:
/// down, then up 60 ms later), with `pressure` and `tilt`. The barrel button and the eraser, which
/// Android's stylus takes, are refused: the Pencil has neither.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn pencil_request(p: &Value) -> Result<pencil::Request, String> {
    for (key, why) in [("button", "no barrel button that is held (its double tap and squeeze aren't sent)"), ("eraser", "no eraser end")] {
        if opt_bool(p, key)? == Some(true) {
            return Err(format!("`{key}` is Android's: the Apple Pencil has {why}"));
        }
    }
    let tilt = match p.get("tilt").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(v.as_f64().ok_or("`tilt` must be a number of radians").map_err(str::to_owned).and_then(stylus::tilt)?),
    };
    Ok(pencil::Request { samples: pencil_samples(p)?, pressure: pen_pressure(p)?, tilt })
}

/// `stylus`'s `pressure`, 1 to 255.
fn pen_pressure(p: &Value) -> Result<Option<u8>, String> {
    match p.get("pressure") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(Some(v.as_u64().and_then(|n| u8::try_from(n).ok()).filter(|n| *n > 0).ok_or("`pressure` must be 1-255")?)),
    }
}

fn pencil_samples(p: &Value) -> Result<Vec<pencil::Sample>, String> {
    let all = |samples: Vec<Sample>| samples.into_iter().map(pencil::Sample::from).collect();
    if let Some(points) = stroke_points(p)? {
        let segments = points.len() - 1;
        let each = Duration::from_millis(opt_u64(p, "duration_ms").unwrap_or(300)) / segments as u32;
        let mut out = Vec::new();
        for (i, pair) in points.windows(2).enumerate() {
            // One touch: only the first segment presses, only the last lifts.
            out.extend(gesture::swipe(pair[0], pair[1], each, Duration::from_millis(17), false).into_iter().filter(|s| match s.phase {
                Phase::Down => i == 0,
                Phase::Up => i + 1 == segments,
                _ => true,
            }));
        }
        return Ok(all(out));
    }
    let at = Point::new(need_f64(p, "x")?, need_f64(p, "y")?);
    let to = (p.get("to_x").and_then(Value::as_f64), p.get("to_y").and_then(Value::as_f64));
    match to {
        (Some(tx), Some(ty)) => {
            let duration = Duration::from_millis(opt_u64(p, "duration_ms").unwrap_or(300));
            Ok(all(gesture::swipe(at, Point::new(tx, ty), duration, Duration::from_millis(17), false)))
        }
        (None, None) => match str_param(p, "phase").unwrap_or("tap") {
            "tap" => Ok(all(gesture::tap(at, Duration::from_millis(opt_u64(p, "hold_ms").unwrap_or(60))))),
            name => {
                let phase = pen_phase(name)?;
                Ok(vec![pencil::Sample { point: at, phase, delay: Duration::ZERO }])
            }
        },
        _ => Err("a stroke needs both `to_x` and `to_y`".into()),
    }
}

fn pen_phase(name: &str) -> Result<stylus::PenPhase, String> {
    stylus::PenPhase::parse(name).ok_or_else(|| format!("unknown phase `{name}` (tap, {})", stylus::PenPhase::NAMES))
}

/// What a `pointer` call asks for, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerRequest {
    pub at: Point,
    /// What to do at `at` (`move` by default).
    pub action: PointerAction,
    pub button: PointerButton,
    /// How long a click holds the button.
    pub hold: Duration,
    /// A drag: press at `at`, move here holding the button, release.
    pub drag_to: Option<Point>,
}

/// `pointer`'s request: x, y, then an `action` there (`move` by default) or a drag to to_x, to_y;
/// the button (`primary` by default) and how long a click holds it (80 ms by default).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn pointer_request(p: &Value) -> Result<PointerRequest, String> {
    let at = Point::new(need_f64(p, "x")?, need_f64(p, "y")?);
    let drag_to = match (p.get("to_x").and_then(Value::as_f64), p.get("to_y").and_then(Value::as_f64)) {
        (Some(x), Some(y)) => Some(Point::new(x, y)),
        (None, None) => None,
        _ => return Err("a drag needs both `to_x` and `to_y`".into()),
    };
    let action = match (str_param(p, "action"), drag_to) {
        (Some(a), Some(_)) => return Err(format!("a drag (`to_x`, `to_y`) takes no `action` (got `{a}`)")),
        (a, _) => a.unwrap_or("move"),
    };
    let action = PointerAction::parse(action).ok_or_else(|| format!("unknown action `{action}` ({})", PointerAction::NAMES))?;
    let button = str_param(p, "button").unwrap_or("primary");
    let button = PointerButton::parse(button).ok_or_else(|| format!("unknown button `{button}` ({})", PointerButton::NAMES))?;
    Ok(PointerRequest { at, action, button, hold: Duration::from_millis(opt_u64(p, "hold_ms").unwrap_or(80)), drag_to })
}

/// `rotary`'s turn on an Apple Watch, in Digital Crown units: `delta` as given, else `ticks` detents.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn crown_delta(p: &Value) -> Result<f64, String> {
    match (p.get("delta").and_then(Value::as_f64), p.get("ticks").and_then(Value::as_i64)) {
        (Some(delta), _) => Ok(delta),
        (None, Some(ticks)) => Ok(ticks as f64 * CROWN_UNITS_PER_TICK),
        (None, None) => Err("give `ticks` (detents) or `delta` (Digital Crown units)".into()),
    }
}

/// `vehicle`'s `area_id`: a number, or a string in decimal or hex (`"0x31"`); default 0, the
/// global area.
pub fn vehicle_area(p: &Value) -> Result<i32, String> {
    match p.get("area_id") {
        None | Some(Value::Null) => Some(0),
        Some(Value::Number(n)) => n.as_i64().and_then(|v| vhal::parse_id(&v.to_string())),
        Some(Value::String(s)) => vhal::parse_id(s),
        Some(_) => None,
    }
    .ok_or_else(|| "`area_id` must be a 32-bit number".into())
}

/// `vehicle`'s `value` as the console's text: strings as given, numbers and booleans written
/// out, arrays comma-separated.
pub fn vehicle_value(p: &Value) -> Result<Option<String>, String> {
    let text = |v: &Value| match v {
        Value::String(s) => Ok(s.clone()),
        Value::Number(_) | Value::Bool(_) => Ok(v.to_string()),
        _ => Err("`value` must be a string, number, boolean or an array of numbers".to_string()),
    };
    match p.get("value") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => items.iter().map(text).collect::<Result<Vec<_>, _>>().map(|t| Some(t.join(","))),
        Some(v) => text(v).map(Some),
    }
}

/// `stylus`'s samples and how long to spread them over: a stroke to `to_x`, `to_y` or through
/// `points` (300 ms by default), else one phase at a point, `tap` (down, up, out of range) by default.
pub fn stylus_samples(p: &Value) -> Result<(Vec<stylus::PenSample>, Duration), String> {
    let coord = |k: &str| -> Result<Option<i32>, String> {
        p.get(k)
            .map(|v| v.as_u64().and_then(|n| i32::try_from(n).ok()).ok_or(format!("`{k}` must be a whole number of pixels")))
            .transpose()
    };
    let at = |k: &str| coord(k)?.ok_or(format!("missing number parameter `{k}`"));
    let (button, eraser) = (opt_bool(p, "button")?.unwrap_or(false), opt_bool(p, "eraser")?.unwrap_or(false));
    let pressure = pen_pressure(p)?;
    let stroke = |points: &[(i32, i32)]| {
        let mut samples = stylus::polyline(points, 10, button, eraser);
        samples.iter_mut().filter(|s| s.phase != stylus::PenPhase::Leave).for_each(|s| s.pressure = pressure);
        (samples, Duration::from_millis(opt_u64(p, "duration_ms").unwrap_or(300)))
    };
    if let Some(points) = stroke_points(p)? {
        if points.iter().any(|q| q.x < 0.0 || q.y < 0.0) {
            return Err("`points` must be on the screen: no negative `x` or `y`".into());
        }
        let points: Vec<(i32, i32)> = points.iter().map(|q| (q.x.round() as i32, q.y.round() as i32)).collect();
        return Ok(stroke(&points));
    }
    let x = at("x")?;
    let y = coord("y")?.ok_or("`x` goes with a `y`")?;
    match (coord("to_x")?, coord("to_y")?) {
        (Some(tx), Some(ty)) => Ok(stroke(&[(x, y), (tx, ty)])),
        (None, None) => {
            let mut samples = match str_param(p, "phase").unwrap_or("tap") {
                "tap" => stylus::tap(x, y, button, eraser),
                name => {
                    let phase = pen_phase(name)?;
                    vec![stylus::PenSample { x, y, phase, pressure: None, button, eraser }]
                }
            };
            samples.iter_mut().for_each(|s| s.pressure = pressure);
            Ok((samples, Duration::ZERO))
        }
        _ => Err("a stroke needs both `to_x` and `to_y`".into()),
    }
}

/// A vehicle property reading as JSON, its value typed by the property (booleans, numbers,
/// arrays of numbers; strings and bytes stay text).
pub fn reading_json(r: &vhal::Reading) -> Value {
    use vhal::PropType as T;
    let num = |s: &str| -> Value {
        s.parse::<i64>().map(Value::from).or_else(|_| s.parse::<f64>().map(Value::from)).unwrap_or_else(|_| s.into())
    };
    let value = match r.prop_type() {
        T::Boolean => Value::Bool(r.value == "true"),
        T::Int32 | T::Int64 | T::Float => num(&r.value),
        T::Int32Vec | T::Int64Vec | T::FloatVec => Value::Array(r.value.split(',').filter(|s| !s.is_empty()).map(num).collect()),
        _ => Value::String(r.value.clone()),
    };
    json!({"property": r.property, "id": format!("{:#010x}", r.id as u32), "area_id": r.area_id, "status": r.status, "value": value})
}

/// `screenshot`'s result: written to `path`, else inline (see [`png_result`]), at the size and
/// format `p` asks for ([`shot_shape`]).
#[cfg(target_os = "macos")]
pub fn screenshot_result(frame: &Frame, p: &Value) -> Result<Value, String> {
    let shape = shot_shape(p)?;
    if shape.is_default() && !frame_wanted(p) {
        return png_result(frame.width, frame.height, encode_png(frame)?, p);
    }
    shaped_result(frame, &shape, p)
}

/// A screenshot's requested size and format (#200): `scale` (a factor in (0, 1]) or `max_size`
/// (the longest side's cap in pixels, 0: full size), `format` (png, jpeg, raw, hash) and `quality` (1-100, JPEG). None of them
/// is the full-size PNG of before. `simulate` (protanopia, deuteranopia, tritanopia, achromatopsia,
/// blur) and `severity` (0-1) show the screen as a viewer with that vision sees it (#675).
pub fn shot_shape(p: &Value) -> Result<Shape, String> {
    let present = |key: &str| p.get(key).filter(|v| !v.is_null());
    let scale = present("scale").map(|v| v.as_f64().ok_or("`scale` must be a number")).transpose()?;
    let whole = |key: &str| present(key).map(|v| v.as_u64().ok_or_else(|| format!("`{key}` must be a whole number, not {v}"))).transpose();
    let format = present("format").map(|v| v.as_str().ok_or("`format` must be a string")).transpose()?;
    let simulate = present("simulate").map(|v| v.as_str().ok_or("`simulate` must be a string")).transpose()?;
    let severity = present("severity").map(|v| v.as_f64().ok_or("`severity` must be a number")).transpose()?;
    let shape = Shape::new(scale, whole("max_size")?, format, whole("quality")?)?.simulating(simulate, severity)?;
    if shape.format == Format::Hash && present("path").is_some() {
        return Err("`format: hash` answers with the hash and makes no image to write to `path`".into());
    }
    Ok(shape)
}

/// `frame` at `shape`, written to `path` or inline like [`png_result`], or handed over unencoded to a
/// caller in [`shot_frame`].
pub fn shaped_result(frame: &Frame, shape: &Shape, p: &Value) -> Result<Value, String> {
    shaped_screen_result(frame, (frame.width, frame.height), shape, p)
}

/// [`shaped_result`] of a `frame` that whoever took it may have shrunk already, from a `screen` this
/// wide and high; `shape` is what is left to do.
pub fn shaped_screen_result(frame: &Frame, screen: (u32, u32), shape: &Shape, p: &Value) -> Result<Value, String> {
    if shape.format == Format::Png && frame_wanted(p) {
        return Ok(hand_over(shape.pixels(frame).into_owned(), screen));
    }
    let (w, h, bytes) = shape.render(frame)?;
    image_result(screen.0, screen.1, (w, h), shape.format, bytes, p)
}

/// A screenshot the device encoded as a full-size PNG (an emulator's own file), at `p`'s shape:
/// passed through untouched when that is the default, else decoded, scaled and re-encoded.
pub fn shaped_png_result(width: u32, height: u32, png: Vec<u8>, p: &Value) -> Result<Value, String> {
    let shape = shot_shape(p)?;
    if shape.is_default() {
        if frame_wanted(p) {
            return Ok(hand_over(sim_core::frame::decode_png(&png)?, (width, height)));
        }
        return png_result(width, height, png, p);
    }
    shaped_result(&sim_core::frame::decode_png(&png)?, &shape, p)
}

/// An encoded screenshot of a `width` x `height` screen, `image` pixels in size, in `format`:
/// [`png_result`]'s shape, its bytes under the format's name (`png`, `jpeg`). A result adds
/// `format` when it isn't PNG and `image_width`/`image_height` when the image isn't the screen's
/// size; `width` and `height` stay the screenshot's full size (not necessarily `screen`'s units).
pub fn image_result<'a>(
    width: u32,
    height: u32,
    image: (u32, u32),
    format: Format,
    bytes: impl Into<Cow<'a, [u8]>>,
    p: &Value,
) -> Result<Value, String> {
    let bytes = bytes.into();
    let mut result = match str_param(p, "path") {
        Some(path) => {
            std::fs::write(path, &bytes).map_err(|e| sim_core::screenshot::write_error(std::path::Path::new(path), &e))?;
            json!({"path": path, "width": width, "height": height})
        }
        None => {
            let mut result = json!({"width": width, "height": height});
            result[format.name()] = match format {
                Format::Hash => json!(String::from_utf8_lossy(&bytes)),
                _ => bytes_field(bytes),
            };
            result
        }
    };
    if format != Format::Png {
        result["format"] = json!(format.name());
    }
    if format == Format::Raw {
        result["pixel_format"] = json!(sim_core::screenshot::RAW_PIXEL_FORMAT);
        result["stride"] = json!(u64::from(image.0) * 4);
    }
    if image != (width, height) {
        result["image_width"] = json!(image.0);
        result["image_height"] = json!(image.1);
    }
    Ok(result)
}

/// A screenshot's answer with `captured_ns`, when simee had its pixels (`sim_hostclock::mono_ns()`),
/// unless it says so already (#5507).
pub fn captured_at(ns: u64, result: Result<Value, String>) -> Result<Value, String> {
    let mut result = result?;
    if let Some(fields) = result.as_object_mut() {
        fields.entry("captured_ns").or_insert_with(|| ns.into());
    }
    Ok(result)
}

/// Checks that a screenshot can go to `path` before another process (the emulator, the Desktop
/// Head Unit) writes it there: its directory exists and the path isn't a directory. A failure names
/// the path and why, as a write here would (#801).
pub fn shot_path_ready(path: &str) -> Result<(), String> {
    use std::io::{Error, ErrorKind};
    let file = std::path::Path::new(path);
    let fail = |e: &Error| Err(sim_core::screenshot::write_error(file, e));
    if file.is_dir() {
        return fail(&Error::from(ErrorKind::IsADirectory));
    }
    match file.parent().filter(|d| !d.as_os_str().is_empty()).map(std::fs::metadata) {
        Some(Err(e)) => fail(&e),
        Some(Ok(m)) if !m.is_dir() => fail(&Error::from(ErrorKind::NotADirectory)),
        _ => Ok(()),
    }
}

/// An encoded screenshot written to `path`, or inline without one: base64 in `png`, or, while
/// the caller takes raw bytes ([`taking_bytes`]), `png` holding `{"binary": <len>}` and the bytes
/// moved beside the result (an owned `png` moves without a copy).
pub fn png_result<'a>(width: u32, height: u32, png: impl Into<Cow<'a, [u8]>>, p: &Value) -> Result<Value, String> {
    image_result(width, height, (width, height), Format::Png, png, p)
}

thread_local! {
    /// `Some` while a caller on this thread takes raw bytes ([`taking_bytes`]), holding the bytes
    /// a result moved out (one field's: a reply carries at most one attachment).
    static TAKEN: RefCell<Option<Option<Vec<u8>>>> = const { RefCell::new(None) };
}

/// Runs `f` (one method call) with this thread taking raw bytes: the first bytes field its result
/// would carry as base64 (`png_result`'s `png`) holds `{"binary": <len>}` instead, and the bytes
/// come back beside the result. Only results built on this thread are taken; any other caller
/// (MCP, a call on another thread) gets base64 as before. Not reentrant: a nested call would end
/// the outer one's taking (nothing nests today).
pub fn taking_bytes<R>(f: impl FnOnce() -> R) -> (R, Option<Vec<u8>>) {
    /// Stops the thread taking bytes however `f` ends, a panic included.
    struct Stop;
    impl Drop for Stop {
        fn drop(&mut self) {
            TAKEN.with(|t| t.borrow_mut().take());
        }
    }
    TAKEN.with(|t| *t.borrow_mut() = Some(None));
    let stop = Stop;
    let r = f();
    let bytes = TAKEN.with(|t| t.borrow_mut().take().flatten());
    drop(stop);
    (r, bytes)
}

/// Runs `f` with this thread's byte taking (if any) paused, so a call nested in another method
/// returns its bytes as base64 for that method to decode; the outer taking resumes after.
pub fn inline_bytes<R>(f: impl FnOnce() -> R) -> R {
    /// Puts the outer taker back however `f` ends.
    struct Resume(Option<Option<Vec<u8>>>);
    impl Drop for Resume {
        fn drop(&mut self) {
            let outer = self.0.take();
            TAKEN.with(|t| *t.borrow_mut() = outer);
        }
    }
    let _resume = Resume(TAKEN.with(|t| t.borrow_mut().take()));
    f()
}

thread_local! {
    /// `Some` while a caller on this thread wants a screenshot's pixels ([`shot_frame`]), holding
    /// them once a screenshot was taken.
    static WANTED: RefCell<Option<Option<Frame>>> = const { RefCell::new(None) };
}

/// Runs `shoot` (a `screenshot` call for a PNG with no `path`, made by another method that draws on
/// it, cuts it or compares it): its answer without the image, and the pixels. A screenshot taken on
/// this thread hands them over as they are; one that comes back as a PNG all the same (from another
/// thread, or a device's own file) is decoded. Encoding a phone's screen to decode it again costs
/// more than the capture (#5153).
pub fn shot_frame(shoot: impl FnOnce() -> Result<Value, String>) -> Result<(Value, Frame), String> {
    /// Puts an outer caller's want back however `shoot` ends.
    struct Restore(Option<Option<Frame>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let outer = self.0.take();
            WANTED.with(|w| *w.borrow_mut() = outer);
        }
    }
    let restore = Restore(WANTED.with(|w| w.borrow_mut().replace(None)));
    let shot = inline_bytes(shoot);
    let frame = WANTED.with(|w| w.borrow_mut().take().flatten());
    drop(restore);
    let mut shot = shot?;
    let png = shot.as_object_mut().and_then(|s| s.remove("png"));
    let frame = match (frame, png) {
        (Some(frame), _) => frame,
        (None, Some(Value::String(png))) => {
            let png = base64::engine::general_purpose::STANDARD.decode(png).map_err(|e| format!("the screenshot's PNG: {e}"))?;
            sim_core::frame::decode_png(&png)?
        }
        _ => return Err("the screenshot came back without a picture".into()),
    };
    Ok((shot, frame))
}

/// Whether a screenshot made for `p` goes to a caller in [`shot_frame`], so encoding it is a waste.
pub fn frame_wanted(p: &Value) -> bool {
    str_param(p, "path").is_none() && WANTED.with(|w| w.borrow().is_some())
}

/// Gives `image` to the caller in [`shot_frame`]: the answer's other fields, as [`image_result`]
/// writes them for a `screen`-sized screen.
fn hand_over(image: Frame, screen: (u32, u32)) -> Value {
    let mut result = json!({"width": screen.0, "height": screen.1});
    if (image.width, image.height) != screen {
        result["image_width"] = json!(image.width);
        result["image_height"] = json!(image.height);
    }
    WANTED.with(|w| {
        if let Some(slot) = &mut *w.borrow_mut() {
            *slot = Some(image);
        }
    });
    result
}

/// A bytes field's value: `{"binary": <len>}` with the bytes moved to this thread's taker when it
/// has none yet, else the bytes as base64 (the text moves into the value; `json!` would copy it).
fn bytes_field(bytes: Cow<'_, [u8]>) -> Value {
    TAKEN.with(|t| match &mut *t.borrow_mut() {
        Some(slot @ None) => {
            let len = bytes.len();
            *slot = Some(bytes.into_owned());
            json!({"binary": len})
        }
        _ => Value::String(base64::engine::general_purpose::STANDARD.encode(&bytes)),
    })
}

/// The whole of the regular file at the absolute `path`, refused past `cap` bytes.
///
/// A relative path would resolve against the server's directory, and a device or FIFO (`/dev/zero`)
/// passes any size check and never ends. The path is checked before it is opened, so a FIFO isn't
/// opened (which would wait for a writer); the opened handle is checked again, and the read is
/// bounded whatever its metadata says. `who` names the method in the refusals.
pub fn read_capped(path: &str, cap: u64, who: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;

    if !std::path::Path::new(path).is_absolute() {
        return Err(format!("{path}: give an absolute path"));
    }
    let regular = |meta: &std::fs::Metadata| -> Result<(), String> {
        if !meta.is_file() {
            return Err(format!("{path}: not a regular file"));
        }
        if meta.len() > cap {
            return Err(format!("{path}: {} bytes is more than {who} reads ({cap})", meta.len()));
        }
        Ok(())
    };
    regular(&std::fs::metadata(path).map_err(|e| format!("{path}: {e}"))?)?;
    let file = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let meta = file.metadata().map_err(|e| format!("{path}: {e}"))?;
    regular(&meta)?;
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(cap + 1).read_to_end(&mut bytes).map_err(|e| format!("{path}: {e}"))?;
    if bytes.len() as u64 > cap {
        return Err(format!("{path}: more than {who} reads ({cap} bytes)"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    #[test]
    fn boot_many_says_where_its_number_comes_from() {
        let given = json!({"concurrency": 3});
        assert_eq!(concurrency_why(&given, 3, 3, "a cap"), "`concurrency` in the call");
        assert_eq!(concurrency_why(&given, 3, 1, "a cap"), "a cap allowed no more; 3 would be `concurrency` in the call");
        let default = "the default, a quarter of the host's CPUs and at least 2";
        assert_eq!(concurrency_why(&json!({}), 4, 4, "a cap"), default);
        assert_eq!(concurrency_why(&json!({}), 4, 2, "a cap"), format!("a cap allowed no more; 4 would be {default}"));
    }

    #[test]
    fn ios_rotate_refuses_androids_lock() {
        let e = refuse_android_rotate_params(&json!({"orientation": "portrait", "lock": true})).expect_err("lock");
        assert!(e.contains("`lock` is Android's"), "{e}");
        assert!(refuse_android_rotate_params(&json!({"user_rotation": 1})).is_err());
        assert_eq!(refuse_android_rotate_params(&json!({"orientation": "portrait", "lock": null})), Ok(()));
    }

    use super::*;

    #[test]
    fn android_key_reads_a_keycode_a_combination_and_a_hold() {
        let key = |p: Value| android_key(&p);
        assert_eq!(key(json!({"usage": 40})), Ok(None), "a HID usage: the other route");
        let k = key(json!({"android_keycode": "META+A"})).expect("ok").expect("some");
        assert_eq!((k.keys.as_slice(), k.long_press, k.hold), (&[117u16, 29][..], false, None));
        assert_eq!(k.stock_command(), "input keycombination 117 29");
        let k = key(json!({"android_keycode": 26, "long_press": true})).expect("ok").expect("some");
        assert_eq!((k.keys.as_slice(), k.hold), (&[26u16][..], Some(sim_core::keys::LONG_PRESS_HOLD)));
        assert_eq!(k.stock_command(), "input keyevent --longpress 26", "stock's own long press when no hold is given");
        assert_eq!(k.answer(), json!({"keys": ["KEYCODE_POWER"], "keycodes": [26], "long_press": true, "hold_ms": 1000}));
        let k = key(json!({"android_keycode": "z", "modifiers": "CTRL+SHIFT", "hold_ms": 300})).expect("ok").expect("some");
        assert_eq!(k.keys, [113, 59, 54]);
        assert_eq!(k.stock_command(), "input keycombination -t 300 113 59 54");
        assert!(key(json!({"modifiers": ["CTRL"], "usage": 4})).expect_err("no keycode").contains("goes with `android_keycode`"));
        assert!(key(json!({"android_keycode": true})).is_err());
        assert!(key(json!({"android_keycode": 70000})).is_err());
        assert!(key(json!({"android_keycode": "A", "modifiers": [1]})).is_err());
        assert!(key(json!({"android_keycode": "A", "hold_ms": -1})).is_err());
        assert!(key(json!({"android_keycode": "A", "hold_ms": 61_000})).is_err());
    }

    /// #1794: `scroll`'s `dx` and `dy` default to 0, so one axis is enough; moving neither is
    /// refused by name instead of answering no strokes.
    #[test]
    fn scroll_takes_one_axis_and_refuses_neither() {
        let (at, dx, dy) = scroll_params(&json!({"x": 100, "y": 200, "dy": 300})).expect("dy alone");
        assert_eq!((at, dx, dy), (Point::new(100.0, 200.0), 0.0, 300.0));
        assert_eq!(scroll_params(&json!({"x": 1, "y": 2, "dx": -40})).expect("dx alone").1, -40.0);
        for p in [json!({"x": 1, "y": 2}), json!({"x": 1, "y": 2, "dx": 0, "dy": 0}), json!({"x": 1, "y": 2, "dx": null})] {
            let e = scroll_params(&p).expect_err("nothing to scroll");
            assert!(e.contains("give dx or dy") && e.contains("both are 0"), "{e}");
        }
        assert_eq!(scroll_params(&json!({"x": 1, "y": 2, "dy": "3"})).expect_err("a string"), "`dy` must be a number");
        assert!(scroll_params(&json!({"y": 2, "dy": 3})).expect_err("no x").contains("`x`"));
    }

    /// #1176: the gesture methods' parameters, read strictly: a wrong type is refused by name
    /// before any planning, and what the planner refuses comes back as it says it.
    #[test]
    fn multi_finger_parameters_are_read_and_bad_ones_refused() {
        use sim_core::geometry::Size;
        use sim_core::multitouch::{PinchDirection, plan_multi_touch, plan_pinch};
        let screen = Size::new(1080.0, 2400.0);
        let r = pinch_request(&json!({"x": 500, "y": 900, "direction": "in", "rotation_degrees": 45, "duration_ms": 400})).expect("pinch");
        assert_eq!(
            (r.center, r.direction, r.rotation_degrees, r.duration_ms),
            (Some(Point::new(500.0, 900.0)), Some(PinchDirection::In), Some(45.0), Some(400))
        );
        let refused = |r: Result<(), String>, want: &str| {
            let e = r.expect_err(want);
            assert!(e.contains(want), "{e} / {want}");
        };
        let pinch = |p: Value| pinch_request(&p).and_then(|r| plan_pinch(&r, screen)).map(drop);
        refused(pinch(json!({"x": 5})), "give both `x` and `y`");
        refused(pinch(json!({"direction": "sideways"})), "unknown pinch direction `sideways`");
        refused(pinch(json!({"scale": "2"})), "`scale` must be a number");
        refused(pinch(json!({"scale": 2, "duration_ms": -1})), "`duration_ms` must be a whole number");
        refused(pinch(json!({"scale": 2, "duration_ms": 20000})), "from 1 to 10000 ms");
        refused(pinch(json!({"scale": 2, "rotation_degrees": 400})), "from -360 to 360");
        refused(pinch(json!({})), "needs direction (in|out), scale, or both");
        let multi = |p: Value| multi_touch_request(&p).and_then(|r| plan_multi_touch(&r, screen)).map(drop);
        refused(multi(json!({})), "missing string parameter `action`");
        refused(multi(json!({"action": "pinch"})), "unknown multi_touch action `pinch`");
        refused(multi(json!({"action": "tap", "fingers": 6})), "fingers must be an integer from 2 to 5");
        refused(multi(json!({"action": "tap", "fingers": 2.5})), "`fingers` must be a whole number");
        refused(multi(json!({"action": "swipe"})), "direction is required for action swipe");
        refused(multi(json!({"action": "swipe", "direction": "north"})), "unknown direction `north`");
        assert!(multi(json!({"action": "longPress", "fingers": 3})).is_ok(), "AutoMobile's spelling");
        let drag = |p: Value| {
            drag_path_request(&p)
                .and_then(|(points, hold, release)| sim_core::multitouch::plan_drag_path(&points, hold, release, screen))
                .map(drop)
        };
        refused(drag(json!({})), "missing array parameter `points`");
        refused(drag(json!({"points": [{"x": 1, "y": 1}, {"x": 2}]})), "points[1] needs a number `y`");
        refused(
            drag(json!({"points": [{"x": 1, "y": 1}, {"x": 2, "y": 2, "duration_ms": "fast"}]})),
            "points[1].duration_ms must be a whole number",
        );
        refused(drag(json!({"points": [{"x": 1, "y": 1}, {"x": 2, "y": 2}], "hold_ms": 4000})), "hold_ms must be from 0 to 3000 ms");
        refused(drag(json!({"points": [{"x": 1, "y": 1}]})), "needs 2 to 100 points, got 1");
        assert!(drag(json!({"points": [{"x": 1, "y": 1}, {"x": 200, "y": 300, "duration_ms": 100}], "release_hold_ms": 300})).is_ok());
        let dnd = |p: Value| drag_and_drop_request(&p).and_then(|r| sim_core::multitouch::plan_drag_and_drop(&r, screen)).map(drop);
        refused(dnd(json!({"to": {"x": 1, "y": 1}})), "missing object parameter `from` ({x, y})");
        refused(dnd(json!({"from": [1, 2], "to": {"x": 1, "y": 1}})), "missing object parameter `from`");
        refused(dnd(json!({"from": {"x": 1}, "to": {"x": 1, "y": 1}})), "`from` needs a number `y`");
        refused(dnd(json!({"from": {"x": 1, "y": 1}, "to": {"x": 1, "y": 1}})), "from and to are 0.0 px apart");
        refused(dnd(json!({"from": {"x": 1, "y": 1}, "to": {"x": 1, "y": 90}, "hold_ms": 100})), "hold_ms must be from 600 to 3000 ms");
        refused(dnd(json!({"from": {"x": 1, "y": 1}, "to": {"x": 1, "y": 90}, "duration_ms": -5})), "`duration_ms` must be a whole number");
        let ok = drag_and_drop_request(&json!({"from": {"x": 1, "y": 1}, "to": {"x": 1, "y": 91}, "duration_ms": 400}))
            .and_then(|r| sim_core::multitouch::plan_drag_and_drop(&r, screen))
            .expect("plan");
        assert_eq!(drag_and_drop_answer(&ok), json!({"hold_ms": 600, "duration_ms": 400, "release_hold_ms": 200, "distance": 90.0}));
    }

    /// `network_shape`'s profile, as iOS has always read it (#416 moved it here for Android to
    /// share): a preset replaces the base, each field then overrides it, loss is capped at 100.
    #[test]
    fn one_apps_profile_is_kept_apart_from_the_devices() {
        use sim_netshape::Profile;
        let app = |id: &str| Some(id.to_owned());
        let slow = Profile { latency_ms: 200, ..Profile::default() };
        let off = app_shape_profile(&json!({"bundle_id": "com.a", "offline": true}), slow.clone()).expect("offline");
        assert_eq!(off, Profile { bundle_id: app("com.a"), offline: true, ..Profile::default() }, "not the device's latency");
        let both = app_shape_profile(&json!({"bundle_id": "com.a", "latency_ms": 5}), off.clone()).expect("both");
        assert_eq!((both.offline, both.latency_ms, &both.bundle_id), (true, 5, &app("com.a")), "the same app's is added to");
        let other = app_shape_profile(&json!({"bundle_id": "com.b", "latency_ms": 5}), off.clone()).expect("other");
        assert_eq!((other.offline, &other.bundle_id), (false, &app("com.b")));
        let device = app_shape_profile(&json!({"latency_ms": 5}), off.clone()).expect("device");
        assert_eq!(device, Profile { latency_ms: 5, ..Profile::default() }, "an app's offline never becomes the device's");
        for none in
            [json!({"bundle_id": "com.a", "preset": "none"}), json!({"preset": "none"}), json!({"bundle_id": "com.a", "offline": false})]
        {
            assert_eq!(app_shape_profile(&none, off.clone()), Ok(Profile::default()), "{none}");
        }
        let fail = app_shape_profile(&json!({"bundle_id": "com.a", "fail": {"kind": "dns"}}), Profile::default()).expect("fail");
        assert_eq!(fail.bundle_id, app("com.a"), "failing calls alone are the app's too");
        assert_eq!(app_shape_profile(&json!({}), slow.clone()), Ok(slow.clone()));
        for now in [&off, &slow] {
            let other = app_shape_profile(&json!({"bundle_id": "com.b", "preset": "none"}), now.clone());
            assert_eq!(other.as_ref(), Ok(now), "com.b had no shaping to end");
        }
        for bad in ["", "com.a b", "com.a\nrule * offline=1"] {
            assert!(app_shape_profile(&json!({"bundle_id": bad, "offline": true}), Profile::default()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_shape_profile_reads_as_ios_always_did() {
        use sim_netshape::Profile;
        let base = Profile { latency_ms: 7, down_kbps: 9, ..Profile::default() };
        assert_eq!(shape_profile(&json!({}), base.clone()), Ok(base.clone()), "nothing asked keeps the base");
        assert_eq!(shape_profile(&json!({"preset": "3g"}), base.clone()), Ok(Profile::preset("3g").expect("3g")));
        let p = shape_profile(
            &json!({"preset": "lte", "latency_ms": 80, "up_kbps": 1, "loss_pct": 100, "offline": true, "port_base": 40000, "port_count": 10}),
            base.clone(),
        )
        .expect("profile");
        assert_eq!(
            p,
            Profile {
                bundle_id: None,
                offline: true,
                latency_ms: 80,
                down_kbps: 12_000,
                up_kbps: 1,
                loss_pct: 100,
                port_base: 40000,
                port_count: 10,
                rules: vec![],
                fail: None,
            }
        );
        let ruled = shape_profile(&json!({"rules": [{"pattern": "example.com", "offline": true}]}), base.clone()).expect("rules");
        assert_eq!((ruled.rules.len(), ruled.rules[0].offline), (1, Some(true)));
        assert_eq!(shape_profile(&json!({"preset": "warp"}), base.clone()), Err("unknown preset `warp`".into()));
        assert!(shape_profile(&json!({"port_base": 70000}), base.clone()).is_err());
        assert!(shape_profile(&json!({"rules": "x"}), base).expect_err("bad rules").starts_with("bad rules: "));
    }

    /// A value out of range, a negative or fractional one and a rule without a pattern are refused,
    /// never clamped, ignored or dropped (#4192).
    #[test]
    fn the_shape_profile_refuses_what_it_would_have_clamped_or_dropped() {
        use sim_netshape::Profile;
        let refused = |p: Value| shape_profile(&p, Profile::default()).expect_err("refused");
        let err = refused(json!({"loss_pct": 150}));
        assert!(err.contains("`loss_pct`") && err.contains("0 to 100"), "{err}");
        assert!(refused(json!({"latency_ms": -5})).contains("`latency_ms` must be a whole number"));
        assert!(refused(json!({"down_kbps": 1.5})).contains("`down_kbps`"));
        assert!(refused(json!({"up_kbps": "fast"})).contains("`up_kbps`"));
        assert!(refused(json!({"loss_pct": 5_000_000_000u64})).contains("out of range"));
        assert!(refused(json!({"port_base": 70000})).contains("0 to 65535"));
        assert!(refused(json!({"rules": [{"offline": true}]})).contains("`pattern`"));
        assert!(refused(json!({"rules": [{"pattern": "", "offline": true}]})).contains("rules[0]"));
        assert!(refused(json!({"rules": [{"pattern": "a.com", "loss_pct": 101}]})).contains("0 to 100"));
        // Neighbors that stay valid: the edges, and null as absent.
        let ok = shape_profile(&json!({"loss_pct": 100, "latency_ms": 0, "down_kbps": null}), Profile::default()).expect("edges");
        assert_eq!((ok.loss_pct, ok.latency_ms), (100, 0));
    }

    #[test]
    fn the_volume_level_takes_0_to_100() {
        assert_eq!(volume_level(&json!({"level": 0})), Ok(0));
        assert_eq!(volume_level(&json!({"level": 100})), Ok(100));
        assert!(volume_level(&json!({"level": 150})).expect_err("150").contains("0 to 100"));
        assert!(volume_level(&json!({"level": 300})).expect_err("300").contains("out of range"));
        assert!(volume_level(&json!({"level": -1})).expect_err("-1").contains("0 to 100"));
        assert!(volume_level(&json!({})).is_err());
    }

    // Unix paths; device sets are iOS (macOS) only.
    #[cfg(unix)]
    #[test]
    fn the_device_set_is_the_set_param_then_the_environment_then_the_default() {
        let env = Some("/farm/set");
        // The default: nothing names a set.
        assert_eq!(device_set_with(&json!({}), None), Ok(None));
        assert_eq!(device_set_with(&json!({"set": null}), None), Ok(None), "null is a missing set");
        // The environment's set, when the call names none.
        assert_eq!(device_set_with(&json!({"device": "booted"}), env), Ok(Some("/farm/set".into())));
        // The call's set, over the environment's; an empty one is the default set.
        assert_eq!(device_set_with(&json!({"set": "/call/set"}), env), Ok(Some("/call/set".into())));
        assert_eq!(device_set_with(&json!({"set": ""}), env), Ok(None));
        let err = device_set_with(&json!({"set": 7}), None).expect_err("not a path");
        assert!(err.contains("set") && err.contains('7'), "{err}");
        assert!(device_set_with(&json!({"set": "rel"}), None).expect_err("relative").contains("absolute"));
    }

    /// #409: a set is named by its real directory, symlinks resolved (`/tmp` is `/private/tmp` on
    /// macOS), so two spellings of one set share one connection; a part that doesn't exist yet
    /// (a set `create` will make) keeps its name under its real parent.
    #[cfg(unix)] // a device set is a `/`-rooted path (iOS simulators, macOS hosts); a Windows temp dir is not
    #[test]
    fn a_device_set_is_named_by_its_real_directory() {
        let dir = sim_core::scratch::Scratch::short("simee-409-real");
        std::fs::create_dir_all(dir.join("set")).expect("dir");
        let real = dir.canonicalize().expect("real");
        let named = |set: String| device_set_with(&json!({"set": set}), None).expect("set").expect("a set");
        let shown = |p: &std::path::Path| p.display().to_string();
        assert_eq!(named(shown(&dir.join("set"))), shown(&real.join("set")));
        assert_eq!(named(format!("{}/./set/", dir.display())), shown(&real.join("set")));
        assert_eq!(named(shown(&dir.join("new/set"))), shown(&real.join("new/set")), "made later by create");
        assert_eq!(device_set_with(&json!({}), Some(&shown(&dir.join("set")))), Ok(Some(shown(&real.join("set")))), "the environment's");
    }

    #[test]
    fn a_tap_or_button_holds_the_platform_default_unless_hold_ms_says() {
        let ms = Duration::from_millis;
        let held = |p: Value| tap_samples(&p, ms(10)).expect("tap")[1].delay;
        assert_eq!(held(json!({"x": 1, "y": 2})), ms(10));
        assert_eq!(held(json!({"x": 1, "y": 2, "hold_ms": 60})), ms(60));
        assert_eq!(held(json!({"x": 1, "y": 2, "hold_ms": 0})), ms(0), "0 is a hold, not a missing one");
        assert_eq!(held(json!({"x": 1, "y": 2, "hold_ms": null})), ms(10), "the CLI sends null without --hold");
        assert_eq!(button(&json!({"button": "home"}), ms(80)), Ok((Button::Home, ms(80))));
        assert_eq!(button(&json!({"button": "home", "hold_ms": 5}), ms(80)), Ok((Button::Home, ms(5))));
    }

    #[test]
    fn a_nested_screenshot_hands_its_pixels_over_and_gives_the_same_ones_as_its_png() {
        let frame = Frame { width: 6, height: 4, rgba: (0..96).map(|i| if i % 4 == 3 { 255 } else { i * 2 }).collect() };
        let png = sim_core::frame::encode_png(&frame).expect("png");
        let shaped = |p: Value| shaped_result(&frame, &shot_shape(&p)?, &p);
        for p in [json!({}), json!({"scale": 0.5}), json!({"max_size": 5}), json!({"simulate": "protanopia"})] {
            let (answer, got) = shot_frame(|| shaped(p.clone())).expect("frame");
            let mut plain = shaped(p.clone()).expect("png");
            let text = plain.as_object_mut().and_then(|o| o.remove("png")).expect("png");
            let bytes = base64::engine::general_purpose::STANDARD.decode(text.as_str().expect("text")).expect("base64");
            assert_eq!(Ok(got), sim_core::frame::decode_png(&bytes), "{p}");
            assert_eq!(answer, plain, "{p}: the rest of the answer");
            // A device's own PNG, and a screenshot from another thread, are decoded.
            let (from_png, again) = shot_frame(|| shaped_png_result(6, 4, png.clone(), &p)).expect("frame");
            assert_eq!((from_png, Ok(&again)), (answer, sim_core::frame::decode_png(&bytes).as_ref()), "{p}");
        }
        let elsewhere = || std::thread::scope(|t| t.spawn(|| shaped(json!({}))).join().expect("thread"));
        assert_eq!(shot_frame(elsewhere).map(|r| r.1), Ok(frame.clone()));
        // A screenshot of a screenshot: the inner caller's pixels are its own, and the outer one
        // gets what the inner one answers.
        let (_, outer) = shot_frame(|| {
            let (_, mut inner) = shot_frame(|| shaped(json!({})))?;
            inner.rgba.fill(7);
            shaped_result(&inner, &Shape::default(), &json!({}))
        })
        .expect("nested");
        assert_eq!(outer.rgba, [7; 96]);
        // Nothing is handed over for a file, after a failure, or once the call is over.
        assert!(shot_frame(|| Ok(json!({"width": 6}))).expect_err("no picture").contains("without a picture"));
        assert_eq!(shot_frame(|| Err("no screen".into())), Err("no screen".into()));
        assert!(std::panic::catch_unwind(|| shot_frame(|| panic!("in the call"))).is_err());
        assert!(!frame_wanted(&json!({})) && shaped(json!({})).expect("png")["png"].is_string());
        let written = shot_frame(|| {
            assert!(!frame_wanted(&json!({"path": "/x.png"})));
            shaped(json!({}))
        });
        assert!(written.is_ok());
    }

    #[test]
    fn bytes_go_beside_the_result_only_while_a_caller_takes_them() {
        let png = b"\x89PNG\r\n\x1a\n\0\xff".to_vec();
        let base64 = json!({"width": 2, "height": 1, "png": base64::engine::general_purpose::STANDARD.encode(&png)});
        let inline = || png_result(2, 1, &png, &json!({}));
        assert_eq!(inline(), Ok(base64.clone()), "nobody takes them: base64, as MCP gets");
        let (result, bytes) = taking_bytes(inline);
        assert_eq!(result, Ok(json!({"width": 2, "height": 1, "png": {"binary": png.len()}})));
        assert_eq!(bytes.as_ref(), Some(&png));
        // One attachment per reply: a second bytes field in the same call stays base64.
        let ((first, second), bytes) = taking_bytes(|| (inline(), inline()));
        assert_eq!((first.map(|r| r["png"].clone()), second), (Ok(json!({"binary": png.len()})), Ok(base64.clone())));
        assert_eq!(bytes.map(|b| b.len()), Some(png.len()));
        // A call that makes no bytes field takes none; another thread's result isn't taken; and
        // the thread stops taking once the call is over, even one that panicked.
        assert_eq!(taking_bytes(|| json!({"width": 2})), (json!({"width": 2}), None));
        let (elsewhere, bytes) = taking_bytes(|| std::thread::scope(|t| t.spawn(inline).join().expect("thread")));
        assert_eq!((elsewhere, bytes), (Ok(base64.clone()), None));
        assert!(std::panic::catch_unwind(|| taking_bytes(|| panic!("in the call"))).is_err());
        assert_eq!(inline(), Ok(base64));
        // With `path` the file holds them and nothing is inline.
        let dir = sim_core::scratch::Scratch::new("simee-png-result");
        let path = dir.join("shot.png");
        let (saved, bytes) = taking_bytes(|| png_result(2, 1, &png, &json!({"path": path.to_str()})));
        assert_eq!((saved.map(|r| r["width"].clone()), bytes), (Ok(json!(2)), None));
        assert_eq!(std::fs::read(&path).ok(), Some(png.clone()));
        std::fs::remove_file(&path).ok();
        // A write that fails names the file and why (#801), not a bare OS error.
        let missing = dir.join("no-dir").join("e.png");
        let e = png_result(2, 1, &png, &json!({"path": missing.to_str()})).expect_err("no directory");
        assert!(e.starts_with(&format!("can't write {}: its directory ", missing.display())) && e.ends_with(" doesn't exist"), "{e}");
        // The same before another process writes it.
        assert_eq!(shot_path_ready(missing.to_str().expect("path")), Err(e));
        let dir = std::env::temp_dir();
        assert!(shot_path_ready(dir.to_str().expect("dir")).expect_err("a directory").ends_with("it is a directory; name a file in it"));
        assert_eq!(shot_path_ready(path.to_str().expect("path")), Ok(()));
        assert_eq!(shot_path_ready("relative.png"), Ok(()));
        #[cfg(unix)]
        {
            let under_file = std::path::Path::new("/dev/null/e.png");
            let e = shot_path_ready(under_file.to_str().expect("path")).expect_err("under a file");
            assert!(e.starts_with("can't write /dev/null/e.png: "), "{e}");
        }
    }

    /// `screenshot`'s size and format (#200): absent is the full-size PNG passed through as it
    /// was; a shaped one carries its bytes under the format's name, the screen's size in width
    /// and height, and the image's beside it.
    #[test]
    fn a_shaped_screenshot_keeps_the_screens_size_and_names_its_format() {
        use base64::engine::general_purpose::STANDARD;
        let frame = Frame { width: 40, height: 20, rgba: [9, 99, 199, 255].repeat(800) };
        let png = encode_png(&frame).expect("png");
        assert_eq!(shot_shape(&json!({})), Ok(Shape::default()));
        let passed = shaped_png_result(40, 20, png.clone(), &json!({})).expect("default");
        assert_eq!(passed, json!({"width": 40, "height": 20, "png": STANDARD.encode(&png)}), "the device's PNG untouched");

        let half = shaped_png_result(40, 20, png.clone(), &json!({"scale": 0.5, "format": "jpeg", "quality": 70})).expect("jpeg");
        assert_eq!((half["width"].clone(), half["height"].clone()), (json!(40), json!(20)), "the screenshot's full size");
        assert_eq!(
            (half["image_width"].clone(), half["image_height"].clone(), half["format"].clone()),
            (json!(20), json!(10), json!("jpeg"))
        );
        assert!(half.get("png").is_none());
        assert!(STANDARD.decode(half["jpeg"].as_str().expect("jpeg")).expect("base64").starts_with(&[0xff, 0xd8, 0xff]));

        // A scaled PNG has no `format`; an image that already fits has no image size.
        let small = shaped_png_result(40, 20, png.clone(), &json!({"max_size": 10})).expect("png");
        assert_eq!((small.get("format"), small["image_width"].clone()), (None, json!(10)));
        let fits = shaped_png_result(40, 20, png.clone(), &json!({"max_size": 100, "format": "jpeg"})).expect("fits");
        assert_eq!((fits.get("image_width"), fits["format"].clone()), (None, json!("jpeg")));

        // `raw` (#121): the RGBA rows as they are, no encode, with their layout in the reply; a
        // file at `path` holds the same bytes.
        let raw_shape = shot_shape(&json!({"format": "raw"})).expect("raw");
        let inline = shaped_result(&frame, &raw_shape, &json!({})).expect("raw");
        assert_eq!(
            (inline["format"].clone(), inline["pixel_format"].clone(), inline["stride"].clone()),
            (json!("raw"), json!("rgba8"), json!(160))
        );
        assert_eq!(STANDARD.decode(inline["raw"].as_str().expect("raw")).expect("base64"), frame.rgba);
        let (_, taken) = taking_bytes(|| shaped_result(&frame, &raw_shape, &json!({})));
        assert_eq!(taken.as_deref(), Some(frame.rgba.as_slice()));
        let half_raw =
            shaped_result(&frame, &shot_shape(&json!({"format": "raw", "scale": 0.5})).expect("shape"), &json!({})).expect("half");
        assert_eq!((half_raw["stride"].clone(), half_raw["image_width"].clone()), (json!(80), json!(20)));
        assert!(shot_shape(&json!({"format": "raw", "quality": 50})).is_err());

        // `hash`: text in the reply, never an attachment or a file.
        let hash_shape = shot_shape(&json!({"format": "hash"})).expect("hash");
        let (hashed, taken) = taking_bytes(|| shaped_result(&frame, &hash_shape, &json!({})).expect("hash"));
        assert_eq!((hashed["format"].clone(), hashed["width"].clone(), taken), (json!("hash"), json!(40), None));
        assert_eq!(hashed["hash"].as_str().map(str::len), Some(16));
        assert_eq!(shaped_png_result(40, 20, png.clone(), &json!({"format": "hash"})).expect("png"), hashed, "the same pixels");
        assert!(shot_shape(&json!({"format": "hash", "path": "/tmp/x"})).expect_err("no file").contains("no image"));

        // Taken raw, a JPEG is the reply's attachment like a PNG; with `path` the file holds it.
        let (result, bytes) = taking_bytes(|| shaped_result(&frame, &shot_shape(&json!({"format": "jpeg"})).expect("shape"), &json!({})));
        let len = bytes.as_ref().map(Vec::len).expect("taken");
        assert_eq!(result.expect("jpeg")["jpeg"], json!({"binary": len}));
        let dir = sim_core::scratch::Scratch::new("simee-shot");
        let path = dir.join("shot.jpg");
        let saved = shaped_png_result(40, 20, png.clone(), &json!({"format": "jpeg", "path": path.to_str()})).expect("saved");
        assert_eq!((saved["path"].as_str(), saved["format"].clone(), saved.get("jpeg")), (path.to_str(), json!("jpeg"), None));
        assert!(std::fs::read(&path).expect("written").starts_with(&[0xff, 0xd8, 0xff]));
        std::fs::remove_file(path).ok();

        // Wrong types and values are refused, not ignored.
        for (p, want) in [
            (json!({"scale": "half"}), "number"),
            (json!({"max_size": -1}), "whole number"),
            (json!({"max_size": 1.5}), "whole number"),
            (json!({"format": 1}), "string"),
            (json!({"format": "webp"}), "WebP"),
            (json!({"quality": 50}), "lossless"),
            (json!({"scale": 2}), "only shrink"),
        ] {
            let e = shaped_png_result(40, 20, png.clone(), &p).expect_err("refused");
            assert!(e.contains(want), "{p}: {e}");
        }
        assert_eq!(shot_shape(&json!({"scale": null, "format": null})), Ok(Shape::default()), "null is absent");
        // #675: a simulation is a shape of its own, severity needs it, and it is checked.
        let seen = shot_shape(&json!({"simulate": "deuteranopia", "severity": 0.5})).expect("simulate");
        assert!(!seen.is_default() && seen.simulate.map(|s| s.severity) == Some(0.5));
        assert!(shot_shape(&json!({"severity": 0.5})).expect_err("alone").contains("needs `simulate`"));
        assert!(shot_shape(&json!({"simulate": 3})).expect_err("type").contains("string"));
        assert!(shot_shape(&json!({"simulate": "blur", "severity": 2})).expect_err("range").contains("between 0 and 1"));
    }

    #[test]
    fn form_factor_inputs_parse() {
        assert_eq!(opt_orientation(&json!({})), Ok(None));
        assert_eq!(opt_orientation(&json!({"orientation": "landscape-left"})), Ok(Some(Orientation::LandscapeLeft)));
        assert!(opt_orientation(&json!({"orientation": "diagonal"})).expect_err("bad").contains("portrait, landscape-right"));
        use sim_core::duo::{Display, Screen};
        assert_eq!(display(&json!({})), Ok(Display::Active));
        assert_eq!(display(&json!({"display": "main"})), Ok(Display::Active));
        assert_eq!(display(&json!({"display": "carplay"})), Ok(Display::CarPlay));
        assert_eq!(display(&json!({"display": "inner"})), Ok(Display::Builtin(Screen::Inner)));
        assert!(display(&json!({"display": "hud"})).is_err());
        assert_eq!(crown_delta(&json!({"ticks": -3})), Ok(-3.0 * CROWN_UNITS_PER_TICK));
        assert_eq!(crown_delta(&json!({"delta": 12.5, "ticks": 1})), Ok(12.5));
        assert!(crown_delta(&json!({})).is_err());
    }

    #[test]
    fn ipad_input_parameters() {
        assert_eq!(opt_edge(&json!({})), Ok(None));
        assert_eq!(opt_edge(&json!({"edge": "bottom"})), Ok(Some(ScreenEdge::Bottom)));
        assert!(opt_edge(&json!({"edge": "bezel"})).expect_err("bad").contains("top, bottom, left, right"));

        use stylus::PenPhase as Pen;
        let phases = |p: Value| pencil_request(&p).map(|r| r.samples.iter().map(|s| s.phase).collect::<Vec<_>>());
        assert_eq!(phases(json!({"x": 1, "y": 2})), Ok(vec![Pen::Down, Pen::Up]), "a tap by default");
        assert_eq!(phases(json!({"x": 1, "y": 2, "phase": "move"})), Ok(vec![Pen::Move]));
        let stroke = pencil_request(&json!({"x": 0, "y": 0, "to_x": 100, "to_y": 50, "duration_ms": 170})).expect("stroke").samples;
        assert_eq!(stroke.first().map(|s| s.phase), Some(Pen::Down));
        assert_eq!(stroke.last().map(|s| (s.phase, s.point)), Some((Pen::Up, Point::new(100.0, 50.0))));
        assert_eq!(phases(json!({"x": 1, "y": 2, "phase": "hover"})), Ok(vec![Pen::Hover]));
        assert_eq!(phases(json!({"x": 1, "y": 2, "phase": "leave"})), Ok(vec![Pen::Leave]));
        let held = pencil_request(&json!({"x": 1, "y": 2, "pressure": 90, "tilt": 0.5})).expect("held");
        assert_eq!((held.pressure, held.tilt), (Some(90), Some(0.5)));
        for (key, value, says) in
            [("pressure", json!(0), "1-255"), ("tilt", json!(2.0), "`tilt` must be from 0"), ("tilt", json!("a"), "radians")]
        {
            let e = pencil_request(&json!({"x": 1, "y": 2, key: value})).expect_err(key);
            assert!(e.contains(says), "{e}");
        }
        for key in ["button", "eraser"] {
            let e = pencil_request(&json!({"x": 1, "y": 2, key: true})).expect_err(key);
            assert!(e.contains(&format!("`{key}` is Android's")), "{e}");
        }
        // What the CLI sends when none of them is asked for.
        let cli = json!({"x": 1, "y": 2, "phase": "tap", "pressure": null, "button": false, "eraser": false});
        assert_eq!(phases(cli.clone()), Ok(vec![Pen::Down, Pen::Up]));
        assert!(pencil_request(&cli).expect("cli").touches().is_some(), "a plain touch");
        assert!(pencil_request(&json!({"x": 1, "y": 2, "button": "yes"})).is_err());
        assert!(pencil_request(&json!({"x": 1, "y": 2, "phase": "press"})).expect_err("unknown").contains("unknown phase"));
        assert_eq!(pencil_request(&json!({"x": 1, "y": 2, "to_x": 3})), Err("a stroke needs both `to_x` and `to_y`".into()));

        let r = pointer_request(&json!({"x": 10, "y": 20})).expect("defaults");
        assert_eq!(
            r,
            PointerRequest {
                at: Point::new(10.0, 20.0),
                action: PointerAction::Move,
                button: PointerButton::Primary,
                hold: Duration::from_millis(80),
                drag_to: None
            }
        );
        let r = pointer_request(&json!({"x": 1, "y": 2, "action": "click", "button": "secondary"})).expect("click");
        assert_eq!((r.action, r.button), (PointerAction::Click, PointerButton::Secondary));
        let drag = pointer_request(&json!({"x": 1, "y": 2, "to_x": 30, "to_y": 40})).expect("drag");
        assert_eq!(drag.drag_to, Some(Point::new(30.0, 40.0)));
        assert!(pointer_request(&json!({"x": 1, "y": 2, "to_x": 30})).expect_err("half").contains("both `to_x` and `to_y`"));
        assert!(
            pointer_request(&json!({"x": 1, "y": 2, "to_x": 3, "to_y": 4, "action": "click"})).expect_err("both").contains("no `action`")
        );
        assert!(pointer_request(&json!({"x": 1, "y": 2, "action": "drag"})).expect_err("drag").contains("move, click, down, up"));
        assert!(pointer_request(&json!({"x": 1, "y": 2, "button": "middle"})).expect_err("middle").contains("primary, secondary"));
        assert!(pointer_request(&json!({"x": 1})).is_err());
    }

    #[test]
    fn stylus_parameters() {
        use stylus::PenPhase::*;
        let phases = |p: Value| stylus_samples(&p).map(|(s, d)| (s.iter().map(|s| s.phase).collect::<Vec<_>>(), d));
        assert_eq!(phases(json!({"x": 1, "y": 2})), Ok((vec![Down, Up, Leave], Duration::ZERO)), "a tap by default");
        assert_eq!(phases(json!({"x": 1, "y": 2, "phase": "hover"})), Ok((vec![Hover], Duration::ZERO)));
        let (stroke, d) = stylus_samples(&json!({"x": 0, "y": 0, "to_x": 100, "to_y": 0, "pressure": 90, "button": true})).expect("stroke");
        assert_eq!((stroke.len(), d), (13, Duration::from_millis(300)));
        assert!(stroke[..12].iter().all(|s| s.pressure == Some(90) && s.button) && stroke[12].phase == Leave);
        assert!(stylus_samples(&json!({"x": 1, "y": 2, "phase": "press"})).expect_err("phase").contains("tap, hover, down"));
        assert_eq!(stylus_samples(&json!({"x": 1, "y": 2, "pressure": 0})), Err("`pressure` must be 1-255".into()));
        assert_eq!(stylus_samples(&json!({"x": 1, "y": 2, "to_x": 3})), Err("a stroke needs both `to_x` and `to_y`".into()));
        assert_eq!(stylus_samples(&json!({"x": -1, "y": 2})), Err("`x` must be a whole number of pixels".into()));
    }

    #[test]
    fn a_stylus_stroke_goes_through_points_in_one_touch() {
        use stylus::PenPhase::*;
        let bent = json!({"points": [{"x": 0, "y": 0}, {"x": 100, "y": 0}, {"x": 100, "y": 100}], "duration_ms": 600, "pressure": 9});
        let (s, d) = stylus_samples(&bent).expect("points");
        assert_eq!((s.len(), d), (23, Duration::from_millis(600)));
        assert_eq!((s[0].phase, s[10].x, s[10].y, s[20].y, s[21].phase, s[22].phase), (Down, 100, 0, 100, Up, Leave));
        assert!(s[1..21].iter().all(|s| s.phase == Move && s.pressure == Some(9)));
        for (p, says) in [
            (json!({"points": [{"x": 0, "y": 0}]}), "takes 2 to 100 points"),
            (json!({"points": [{"x": 0, "y": 0}, {"x": 1}]}), "points[1] needs a number `y`"),
            (json!({"points": [{"x": 0, "y": 0}, {"x": -1, "y": 0}]}), "no negative"),
            (json!({"points": [{"x": 0, "y": 0}, {"x": 1, "y": 0}], "x": 4}), "leave out `x`"),
            (json!({"points": "a"}), "must be an array"),
        ] {
            assert!(stylus_samples(&p).expect_err("refused").contains(says), "{p}");
        }
        // The Apple Pencil's: down once, up once, through the corner.
        let ipad = pencil_request(&json!({"points": bent["points"]})).expect("points").samples;
        let count = |phase| ipad.iter().filter(|s| s.phase == phase).count();
        assert_eq!((count(stylus::PenPhase::Down), count(stylus::PenPhase::Up)), (1, 1));
        assert!(ipad.iter().any(|s| s.point == Point::new(100.0, 0.0)));
    }

    #[test]
    fn vehicle_parameters_and_readings() {
        assert_eq!(vehicle_area(&json!({})), Ok(0));
        assert_eq!(vehicle_area(&json!({"area_id": 49})), Ok(49));
        assert_eq!(vehicle_area(&json!({"area_id": "0x31"})), Ok(49));
        assert!(vehicle_area(&json!({"area_id": true})).is_err());
        assert_eq!(vehicle_value(&json!({})), Ok(None));
        assert_eq!(vehicle_value(&json!({"value": "drive"})), Ok(Some("drive".into())));
        assert_eq!(vehicle_value(&json!({"value": 12.5})), Ok(Some("12.5".into())));
        assert_eq!(vehicle_value(&json!({"value": false})), Ok(Some("false".into())));
        assert_eq!(vehicle_value(&json!({"value": [2, 0]})), Ok(Some("2,0".into())));
        assert!(vehicle_value(&json!({"value": {"a": 1}})).is_err());
        let r = |id: u32, value: &str| vhal::Reading {
            property: vhal::label(id as i32),
            id: id as i32,
            area_id: 0,
            status: "available".into(),
            value: value.into(),
        };
        assert_eq!(reading_json(&r(0x1140_0400, "8"))["value"], json!(8));
        assert_eq!(reading_json(&r(0x1140_0400, "8"))["id"], json!("0x11400400"));
        assert_eq!(reading_json(&r(0x1160_0207, "12.5"))["value"], json!(12.5));
        assert_eq!(reading_json(&r(0x1120_0407, "true"))["value"], json!(true));
        assert_eq!(reading_json(&r(0x1141_0a01, "2,0"))["value"], json!([2, 0]));
        assert_eq!(reading_json(&r(0x1110_0101, "Toy Car"))["value"], json!("Toy Car"));
    }

    #[test]
    fn a_swipe_moves_as_often_as_asked_and_takes_the_same_time() {
        let p = json!({"x1": 0, "y1": 0, "x2": 0, "y2": 100, "duration_ms": 400});
        let moves = |samples: &[Sample]| samples.iter().filter(|s| s.phase == Phase::Move).count();
        assert_eq!(moves(&swipe_samples(&p).expect("a swipe")), 24);
        let fast = swipe_samples_every(&p, Duration::from_millis(8)).expect("a swipe");
        let took: Duration = fast.iter().filter(|s| s.phase == Phase::Move).map(|s| s.delay).sum();
        assert_eq!((moves(&fast), took), (50, Duration::from_millis(400)));
    }

    #[test]
    fn remote_swipes_cross_the_touch_surface() {
        let up = remote_swipe_samples(&json!({"direction": "up"})).expect("up");
        assert_eq!((up[0].phase, up.last().map(|s| s.phase)), (Phase::Down, Some(Phase::Up)));
        assert!(up[0].point.y > up.last().map_or(1.0, |s| s.point.y));
        assert!(up.iter().all(|s| (0.0..=1.0).contains(&s.point.x) && (0.0..=1.0).contains(&s.point.y)));
        let right = remote_swipe_samples(&json!({"direction": "right"})).expect("right");
        assert!(right[0].point.x < right.last().map_or(0.0, |s| s.point.x));
        assert!(remote_swipe_samples(&json!({"direction": "diagonal"})).is_err());
    }
}
