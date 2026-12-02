//! `scene_describe` and `scene_render` (#156): one device's 3D scene as the desktop's view would
//! frame it, for a client with no window. They read what the scene is made of (the device's body
//! as `device_finish` resolves it, its saved finish and environment, this process's scene: the
//! camera and the device's turn, and the device's screen when it runs) and hand the rest to
//! `sim_core::scene::describe`, which places and solves it with the desktop's own camera.

use serde_json::{Value, json};
use sim_core::finish::{self, Choice};
use sim_core::frame::Frame;
use sim_core::platform::Platform;
use sim_core::scene::describe::{self, Ask};

use crate::methods::Session;
use crate::params::{opt_bool, opt_u64, png_result};

pub const METHODS: &[&str] = &["scene_describe", "scene_render"];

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
    })
}

pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let o = options(p)?;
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
    let ask_of = |shown| Ask { body: body.clone(), finish, pose: scene.camera, turn: scene.turn(&device), size: o.size, shown, hinge };
    let on = json!({"device": device, "platform": platform, "set": p.get("set")});
    match method {
        "scene_describe" => {
            // The frame's size as the device shows it (a folded foldable's cover screen, a landscape
            // frame): which screen it goes on. A device that isn't running shows its first screen.
            let shown = crate::methods::dispatch(s, "screen", &on).ok().and_then(|v| size_of(&v));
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
            let (screen, frame_error) = if o.frame { screen_frame(s, platform, &device, p) } else { (None, None) };
            let a = ask_of(screen.as_ref().map(|f| (f.width, f.height)));
            let solved = describe::solve(&a)?;
            let picture = describe::render(&a, &solved, screen.as_ref(), o.transparent);
            let png = sim_core::frame::encode_png(&picture)?;
            let mut out = png_result(picture.width, picture.height, png, p)?;
            out["device"] = json!(device);
            out["body"] = json!(body.id);
            out["frame"] = json!(screen.is_some());
            if let Some(e) = frame_error {
                out["frame_error"] = json!(e);
            }
            out["scene_revision"] = json!(scene.revision);
            Ok(out)
        }
        other => Err(format!("unknown scene method `{other}`")),
    }
}

/// `width` and `height` of a `screen` or `screenshot` answer.
fn size_of(v: &Value) -> Option<(u32, u32)> {
    let side = |k: &str| v[k].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0);
    Some((side("width")?, side("height")?))
}

/// The device's screen now, upright, for the drawn screen: none, with why, when it can't be read
/// (a device that isn't running).
fn screen_frame(s: &mut Session, platform: Platform, device: &str, p: &Value) -> (Option<Frame>, Option<String>) {
    let ask = json!({"device": device, "platform": platform, "set": p.get("set")});
    let shot = match crate::methods::dispatch(s, "screenshot", &ask) {
        Ok(v) => v,
        Err(e) => return (None, Some(e)),
    };
    match decode(&shot) {
        Ok(f) => (Some(f), None),
        Err(e) => (None, Some(e)),
    }
}

/// The frame in a `screenshot` answer's base64 `png`.
fn decode(shot: &Value) -> Result<Frame, String> {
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
        assert_eq!(o, Options { size: describe::DEFAULT_SIZE, hinge: None, transparent: false, frame: true });
        let o = options(&json!({"width": 320, "height": 240, "hinge": 90, "transparent": true, "frame": false})).expect("given");
        assert_eq!(o, Options { size: (320, 240), hinge: Some(90.0), transparent: true, frame: false });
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
        let root = std::path::PathBuf::from("/tmp").join(format!("sa-scene-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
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
        let _ = std::fs::remove_dir_all(&root);
    }
}
