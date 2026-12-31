//! `scene_describe`, `scene_render`, `scene_locate` and `scene_tap` (#156): one device's 3D scene
//! as the desktop's view would frame it, for a client with no window, and a point of its picture
//! as the device pixel it lands on. They read what the scene is made of (the device's body
//! as `device_finish` resolves it, its saved finish and environment, this process's scene: the
//! camera and the device's turn, and the device's screen when it runs) and hand the rest to
//! `sim_body::scene::describe`, which places and solves it with the desktop's own camera and casts
//! a point through the desktop's own picker.

use std::sync::Arc;

use serde_json::{Value, json};
use sim_body::body::Body;
use sim_body::finish::{self, Choice};
use sim_body::scene::describe::{self, Ask};
use sim_body::scene::pick;
use sim_core::frame::Frame;
use sim_core::platform::Platform;
use sim_core::renderer::{self, Pick, Request};

use crate::methods::Session;
use crate::params::{need_f64, opt_bool, opt_u64, png_result, str_param};
use crate::scene_fold::{Shown, Tape};

pub const METHODS: &[&str] = &["scene_describe", "scene_render", "scene_locate", "scene_tap"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// What a call asks beyond its device: the slot, a hinge angle, and for a render the background
/// and whether the device's screen goes on it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Options {
    size: (u32, u32),
    hinge: Option<f64>,
    transparent: bool,
    frame: bool,
    /// `scene_render`'s renderer: software unless the call asks.
    renderer: Request,
}

/// Reads [`Options`]: what the schema's defaults say for each key a call leaves out.
pub(crate) fn options(p: &Value) -> Result<Options, String> {
    let hinge = match p.get("hinge") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_f64().ok_or_else(|| format!("`hinge` must be a number, not {v}"))?),
    };
    Ok(Options {
        size: describe::size(opt_u64(p, "width"), opt_u64(p, "height"))?,
        hinge,
        transparent: opt_bool(p, "transparent")?.unwrap_or(false),
        frame: opt_bool(p, "frame")?.unwrap_or(true),
        renderer: match p.get("renderer") {
            None | Some(Value::Null) => Request::Software,
            Some(Value::String(name)) => Request::parse(name).map_err(|e| e.replace("renderer", "`renderer`"))?,
            Some(v) => return Err(format!("`renderer` must be auto, gpu or software, not {v}")),
        },
    })
}

pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let o = options(p)?;
    if let Some(id) = str_param(p, "body") {
        return of_type(method, &crate::finish::named_body(id)?, o, p);
    }
    let (platform, device) = crate::methods::resolve(s, p)?;
    let body = crate::finish::device_body(s, platform, &device, p)?.ok_or_else(|| format!("no 3D body for `{device}`"))?;
    let hinge = describe::hinge(&body, o.hinge)?;
    // The saved case color; one the body is no longer sold in draws as the body's own.
    let choice = crate::finish::store().and_then(|st| st.read(&device)).unwrap_or(Choice::Default);
    let (finish, finish_note) = match finish::resolve(&body, &choice) {
        Ok(f) => (f, None),
        Err(e) => (body.finish, Some(e)),
    };
    let scene = crate::scene::snapshot();
    // The call's own angle, else the one `scene_set` keeps for the device (checked when it was set).
    let hinge = hinge.or_else(|| scene.hinge(&device).and_then(|h| describe::hinge(&body, Some(f64::from(h))).ok().flatten()));
    let ask_of =
        |shown| Ask { body: body.clone(), finish, pose: scene.camera, turn: scene.turn(&device), size: o.size, shown, hinge, angles: None };
    let on = json!({"device": device, "platform": platform, "set": p.get("set")});
    match method {
        "scene_describe" => {
            let shown = shown(s, &on);
            let a = ask_of(shown);
            let solved = describe::solve(&a)?;
            let mut out = describe::describe(&a, &solved);
            out["device"] = json!(device);
            out["platform"] = json!(platform);
            out["finish"]["choice"] = json!(choice.text());
            if let Some(note) = finish_note {
                out["finish"]["note"] = json!(note);
            }
            out["environment"] = crate::methods::dispatch(s, "environment", &on).unwrap_or(Value::Null);
            out["scene_revision"] = json!(scene.revision);
            Ok(out)
        }
        "scene_render" => {
            let recording = recording_source(p)?;
            if recording.is_some() && !o.frame {
                return Err("`source` is what the screen shows: leave out `frame` false".into());
            }
            // A moment of the last change: its camera, turn and hinge partway, as the window eases them.
            let moment = at_ms(p)?.map(|ms| scene.at(Some(&device), ms));
            // Chosen before a picture is read: a process that hands the call on draws nothing itself.
            let needs = sim_core::renderer::Needs {
                f_number: moment.as_ref().map_or(scene.camera, |m| m.pose).f_number.is_some(),
                other: if o.transparent {
                    Some("`transparent` isn't drawn on the GPU yet")
                } else if moment.is_some() {
                    Some("`at_ms` isn't drawn on the GPU yet")
                } else {
                    None
                },
            };
            let (pick, note) = match renderer::choose(o.renderer, &crate::scene_renderer::have(), needs)? {
                renderer::Choice::Run { pick, note, .. } => (pick, note),
                renderer::Choice::HandOff => return crate::scene_renderer::hand_off("scene_render", p),
            };
            let mut warnings = Vec::new();
            let mut tape = match &recording {
                Some((id, _)) => Some(Tape::open(s, id, &device, &body, &mut warnings)?),
                None => None,
            };
            let (screen, frame_error) = match (&recording, &tape) {
                // A fold's pictures are read once its hinge is known.
                (Some((_, at_ns)), Some(tape)) if tape.fold.is_none() => (Some(tape.frame(s, *at_ns)?), None),
                (None, _) if o.frame => screen_frame(s, platform, &device, p),
                _ => (None, None),
            };
            let mut a = ask_of(screen.as_ref().map(|f| (f.width, f.height)));
            if let Some(m) = &moment {
                a.pose = m.pose;
                a.angles = Some(m.turn);
                // The call's own angle still wins; else the change's, checked against the body.
                if o.hinge.is_none()
                    && let Some(h) = m.hinge
                {
                    a.hinge = describe::hinge(&body, Some(f64::from(h))).ok().flatten();
                }
            }
            // Only the call's own angle moves a recorded hinge: the one the scene keeps is the device's now.
            let script = o.hinge.and(hinge);
            let at_ns = recording.as_ref().map_or(0, |(_, at_ns)| *at_ns);
            let shown = match tape.as_mut().and_then(|t| t.fold_at(at_ns, script, &crate::progress::call_canceled)) {
                Some(fold) => fold?,
                None => Shown::one(screen.map(Arc::new)),
            };
            warnings.extend(tape.as_ref().and_then(|t| t.fold.as_ref()?.warning()));
            a.hinge = shown.glasses.as_ref().map_or(a.hinge, |g| Some(g.hinge));
            let solved = shown.solve(&a, describe::camera_of(a.pose), a.angles.unwrap_or_else(|| describe::turn_of(a.turn)))?;
            let picture = match pick {
                Pick::Software => shown.render(&a, &solved, o.transparent, None),
                Pick::Gpu => gpu_picture(s, &a, &scene, &device, platform, &shown)?,
            };
            let png = sim_core::frame::encode_png(&picture)?;
            let mut out = png_result(picture.width, picture.height, png, p)?;
            out["device"] = json!(device);
            out["body"] = json!(body.id);
            out["frame"] = json!(shown.live.is_some());
            out["renderer"] = json!(pick.name());
            if let Some(n) = note {
                out["renderer_note"] = json!(n);
            }
            if let Some(e) = frame_error {
                out["frame_error"] = json!(e);
            }
            out["scene_revision"] = json!(scene.revision);
            if recording.is_some() {
                out["source"] = json!("recording");
                out["warnings"] = json!(warnings);
            }
            if let Some(m) = moment {
                out["progress"] = json!(round4(m.progress));
            }
            Ok(out)
        }
        "scene_locate" | "scene_tap" => {
            let at = point(p, o.size)?;
            let shown = shown(s, &on);
            let a = ask_of(shown);
            let solved = describe::solve(&a)?;
            let live =
                a.body.screen(solved.placement.display).ok_or_else(|| format!("{} has no screen to show a frame on", a.body.name))?;
            // The device's pixels: its frame's as `screen` reports them, else the screen's own.
            let px = shown.unwrap_or(live.px);
            let mut out = json!({"device": device, "at": at, "on_screen": false, "scene_revision": scene.revision});
            let Some(uv) = describe::locate(&a, &solved, at) else {
                if method == "scene_tap" {
                    return Err(format!(
                        "({}, {}) of the {}x{} slot isn't on {device}'s drawn screen: it is off it, or the screen is turned away, \
                         edge on or behind another part of the body (scene_render draws the slot; scene_locate checks a point)",
                        at[0], at[1], o.size.0, o.size.1
                    ));
                }
                return Ok(out);
            };
            let (x, y) = pick::pixel(uv, px);
            let (x, y) = (round2(x), round2(y));
            out["on_screen"] = json!(true);
            out["uv"] = json!([round4(uv[0]), round4(uv[1])]);
            out["x"] = json!(x);
            out["y"] = json!(y);
            out["screen"] = json!({"width": px.0, "height": px.1, "display": describe::display_name(solved.placement.display)});
            if method == "scene_tap" {
                let mut tap = json!({"device": device, "platform": platform, "set": p.get("set"), "x": x, "y": y});
                if let Some(hold) = p.get("hold_ms").filter(|v| !v.is_null()) {
                    tap["hold_ms"] = hold.clone();
                }
                crate::methods::dispatch(s, "tap", &tap)?;
            }
            Ok(out)
        }
        other => Err(format!("unknown scene method `{other}`")),
    }
}

/// `scene_describe` and `scene_render` of a device type with no device (#4335): its body in its own
/// color, upright under the scene's camera, with dark glass. What a device has (a turn, a kept hinge
/// angle, an environment, a frame) isn't in it.
fn of_type(method: &str, body: &std::sync::Arc<Body>, o: Options, p: &Value) -> Result<Value, String> {
    if p.get("device").is_some_and(|v| !v.is_null()) {
        return Err("`body` draws a device type with no device: give `device` or `body`, not both".into());
    }
    if let Some(key) = ["at_ms", "set", "source"].into_iter().find(|k| p.get(*k).is_some_and(|v| !v.is_null())) {
        return Err(format!("`{key}` is a device's: `body` draws a device type with no device"));
    }
    let scene = crate::scene::snapshot();
    let hinge = describe::hinge(body, o.hinge)?;
    let (finish, pose) = (body.finish, scene.camera);
    let a = Ask { body: body.clone(), finish, pose, turn: Default::default(), size: o.size, shown: None, hinge, angles: None };
    let solved = describe::solve(&a)?;
    if method == "scene_describe" {
        let mut out = describe::describe(&a, &solved);
        out["device"] = Value::Null;
        out["platform"] = json!(body.platform);
        out["finish"]["choice"] = json!(Choice::Default.text());
        out["environment"] = Value::Null;
        out["scene_revision"] = json!(scene.revision);
        return Ok(out);
    }
    if o.renderer == Request::Gpu {
        return Err("`renderer` \"gpu\": `body` isn't drawn on the GPU yet; use \"auto\" or \"software\"".into());
    }
    let picture = describe::render(&a, &solved, None, o.transparent);
    let png = sim_core::frame::encode_png(&picture)?;
    let mut out = png_result(picture.width, picture.height, png, p)?;
    out["device"] = Value::Null;
    out["body"] = json!(body.id);
    out["frame"] = json!(false);
    out["renderer"] = json!(Pick::Software.name());
    out["scene_revision"] = json!(scene.revision);
    Ok(out)
}

/// One picture from the registered GPU renderer: the scene as it is now (a take of one frame at 0 s).
fn gpu_picture(
    s: &mut Session,
    a: &Ask,
    scene: &sim_body::scene::Scene,
    device: &str,
    platform: Platform,
    shown: &Shown,
) -> Result<Frame, String> {
    let renderer = crate::scene_renderer::current().ok_or("the GPU renderer went away")?;
    let rest = if a.body.fold.is_some() { Some(describe::solve(a)?.placement.hinge) } else { None };
    let mut pose = sim_body::scene::record::Track::new(scene.clone(), device, rest).pose(0.0, None);
    pose.hinge = a.hinge.or(pose.hinge);
    let on = json!({"device": device, "platform": platform});
    let environment = crate::methods::dispatch(s, "environment", &on).unwrap_or(Value::Null);
    let spec = crate::scene_renderer::TakeSpec { ask: a.clone(), device: device.to_owned(), environment };
    let mut take = renderer.open(&spec).map_err(|e| format!("the GPU renderer couldn't open the picture: {e}"))?;
    let master = take.frame(&pose, 0.0, shown).map_err(|e| e.to_string())?;
    if (master.width, master.height) != a.size {
        return Err(format!("the GPU renderer drew {}x{}, not {}x{}", master.width, master.height, a.size.0, a.size.1));
    }
    Ok(master.to_8bit())
}

/// The frame's size as the device shows it (a folded foldable's cover screen, a landscape frame):
/// which screen it goes on. None for a device that isn't running, which shows its first screen.
pub(crate) fn shown(s: &mut Session, on: &Value) -> Option<(u32, u32)> {
    crate::methods::dispatch(s, "screen", on).ok().and_then(|v| size_of(&v))
}

/// `scene_render`'s `source`: a recording's id, and the time on its clock in nanoseconds.
fn recording_source(p: &Value) -> Result<Option<(String, u64)>, String> {
    let o = match p.get("source") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(o)) => o,
        Some(v) => return Err(format!("`source` is {{\"recording\": <id>, \"at_ms\": 0}}, not {v}")),
    };
    if let Some(k) = o.keys().find(|k| !matches!(k.as_str(), "recording" | "at_ms")) {
        return Err(format!("`source` has no `{k}`; it takes `recording` and `at_ms`"));
    }
    let id = o.get("recording").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or("`source.recording` is a recording's id")?;
    let at_ms = match o.get("at_ms") {
        None | Some(Value::Null) => 0,
        Some(v) => v.as_u64().ok_or("`source.at_ms` must be a whole number of milliseconds")?,
    };
    Ok(Some((id.to_owned(), at_ms.saturating_mul(1_000_000))))
}

/// `scene_render`'s `at_ms`: how long after the scene's last change set off to draw it.
fn at_ms(p: &Value) -> Result<Option<u32>, String> {
    match p.get("at_ms") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| format!("`at_ms` is a whole number of milliseconds, 0 or more, not {v}")),
    }
}

/// `x` and `y`: a point of the slot, pixels from its top-left (`scene_render`'s picture).
fn point(p: &Value, (w, h): (u32, u32)) -> Result<[f32; 2], String> {
    let (x, y) = (need_f64(p, "x")?, need_f64(p, "y")?);
    if !(x.is_finite() && y.is_finite() && (0.0..=f64::from(w)).contains(&x) && (0.0..=f64::from(h)).contains(&y)) {
        return Err(format!("({x}, {y}) is outside the {w}x{h} slot: `x` is 0 to {w} and `y` 0 to {h}, the slot's pixels"));
    }
    Ok([x as f32, y as f32])
}

fn round2(v: f32) -> f64 {
    (f64::from(v) * 100.0).round() / 100.0
}

fn round4(v: f32) -> f64 {
    (f64::from(v) * 10_000.0).round() / 10_000.0
}

/// The angle a `scene_set` asks the device's hinge to be drawn at, checked against the device's
/// body (a foldable's, within its range); none when it asks none.
pub(crate) fn hinge_to_set(s: &mut Session, p: &Value) -> Result<Option<f32>, String> {
    let angle = match p.get("hinge") {
        None | Some(Value::Null) => return Ok(None),
        Some(v) => v.as_f64().ok_or_else(|| format!("`hinge` must be a number, not {v}"))?,
    };
    let (platform, device) = crate::methods::resolve(s, p)?;
    let body = crate::finish::device_body(s, platform, &device, p)?.ok_or_else(|| format!("no 3D body for `{device}`"))?;
    describe::hinge(&body, Some(angle))
}

/// Folds the device `p` names to `angle` through `fold`, as the window's hinge drag does: `fold`'s
/// answer goes in `out`, or `fold_error` when the device couldn't (one that isn't running). The
/// scene keeps the drawn angle either way. `duration_ms` is an iOS fold's sweep.
pub(crate) fn fold_to(s: &mut Session, p: &Value, angle: f32, out: &mut Value) {
    let mut ask = json!({"device": p.get("device"), "platform": p.get("platform"), "set": p.get("set"), "angle": angle});
    let ios = crate::methods::resolve(s, p).is_ok_and(|(platform, _)| platform == Platform::Ios);
    if let Some(ms) = p.get("duration_ms").and_then(Value::as_u64).filter(|_| ios) {
        ask["duration"] = json!(ms as f64 / 1000.0);
    }
    match crate::methods::dispatch(s, "fold", &ask) {
        Ok(v) => out["fold"] = v,
        Err(e) => out["fold_error"] = json!(e),
    }
}

/// `width` and `height` of a `screen` or `screenshot` answer.
fn size_of(v: &Value) -> Option<(u32, u32)> {
    let side = |k: &str| v[k].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0);
    Some((side("width")?, side("height")?))
}

/// The device's screen now, upright, for the drawn screen: none, with why, when it can't be read
/// (a device that isn't running).
pub(crate) fn screen_frame(s: &mut Session, platform: Platform, device: &str, p: &Value) -> (Option<Frame>, Option<String>) {
    let ask = json!({"device": device, "platform": platform, "set": p.get("set")});
    match crate::params::shot_frame(|| crate::methods::dispatch(s, "screenshot", &ask)) {
        Ok((_, f)) => (Some(f), None),
        Err(e) => (None, Some(e)),
    }
}

/// The frame in an answer's base64 `png`.
pub(crate) fn decode(shot: &Value) -> Result<Frame, String> {
    use base64::Engine as _;
    let text = shot["png"].as_str().ok_or("the screenshot came back without a PNG")?;
    let png = base64::engine::general_purpose::STANDARD.decode(text).map_err(|e| e.to_string())?;
    sim_core::frame::decode_png(&png)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;

    #[test]
    fn options_default_and_say_what_is_wrong() {
        let o = options(&json!({})).expect("defaults");
        assert_eq!(o, Options { size: describe::DEFAULT_SIZE, hinge: None, transparent: false, frame: true, renderer: Request::Software });
        let o = options(&json!({"width": 320, "height": 240, "hinge": 90, "transparent": true, "frame": false})).expect("given");
        assert_eq!(o, Options { size: (320, 240), hinge: Some(90.0), transparent: true, frame: false, renderer: Request::Software });
        assert!(options(&json!({"hinge": "half"})).expect_err("hinge").contains("`hinge` must be a number"));
        assert!(options(&json!({"width": 2})).expect_err("width").contains("`width`"));
        assert!(options(&json!({"transparent": "yes"})).is_err());
    }

    #[test]
    fn a_screen_answer_gives_its_size_and_a_bad_one_none() {
        assert_eq!(size_of(&json!({"width": 1080, "height": 2424})), Some((1080, 2424)));
        assert_eq!(size_of(&json!({"width": 0, "height": 2424})), None);
        assert_eq!(size_of(&json!({"error": "not running"})), None);
    }

    #[test]
    fn a_screenshot_answer_decodes_to_its_frame() {
        let f = Frame { width: 2, height: 1, rgba: vec![1, 2, 3, 255, 4, 5, 6, 255] };
        let png = sim_core::frame::encode_png(&f).expect("png");
        let shot = json!({"width": 2, "height": 1, "png": base64::engine::general_purpose::STANDARD.encode(png)});
        assert_eq!(decode(&shot), Ok(f));
        assert!(decode(&json!({"path": "/tmp/x.png"})).expect_err("no png").contains("without a PNG"));
        assert!(decode(&json!({"png": "!!"})).is_err());
    }

    /// A running AVD whose config can't be read has no body to guess (#1515): both methods return
    /// the read error, not a generic body or "no 3D body".
    #[cfg(unix)]
    #[test]
    fn a_running_avd_that_cant_be_read_answers_the_read_error() {
        let root = sim_core::scratch::Scratch::short("sa-scene");
        let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let mut s = Session::with_android(android.clone());
        let _adb = sim_android::testing::fake_adb(&android);
        let _emulator = sim_android::testing::fake_emulator(&android, "phone");
        std::fs::write(root.join("avd/phone.avd/config.ini"), "not = an [avd").expect("garble");
        std::fs::remove_file(image.join("system.img")).expect("no image");
        let p = json!({"device": "phone", "platform": "android", "frame": false});
        for method in METHODS {
            let e = call(&mut s, method, &p).expect_err("unreadable");
            assert!(e.contains("can't be read") && !e.contains("no 3D body"), "{method}: {e}");
        }
    }
}
