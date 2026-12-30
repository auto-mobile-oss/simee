//! The 3D view's scene (#156): `scene_get` and `scene_set`. The API owns the scene state, one
//! per process (the desktop window serves the API in its own process, so its scene is the one a
//! client sets); the window draws what it says and writes its own gestures back through
//! [`publish`]. The state and its rules are `sim_body::scene`.

use std::sync::{Mutex, MutexGuard, OnceLock};

use std::collections::BTreeMap;

use serde_json::Value;
use sim_body::scene::{Ease, Edit, Layout, Scene, View};

use crate::params::{opt_bool, str_param};

/// The state is the process's: tests that set it take this, and start from the default.
#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

pub const METHODS: &[&str] = &["scene_get", "scene_set"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

static SCENE: Mutex<Option<Scene>> = Mutex::new(None);

fn lock() -> MutexGuard<'static, Option<Scene>> {
    SCENE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The scene now, for a renderer that follows it (no JSON in between).
pub fn snapshot() -> Scene {
    lock().clone().unwrap_or_default()
}

/// The revision of the scene now: a follower compares it with the one it drew.
pub fn revision() -> u64 {
    lock().as_ref().map_or(0, |s| s.revision)
}

/// Called after every change to the scene, so a window asleep until its next event wakes to draw it.
static ON_CHANGE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Registers what runs after a change (once per process; a later one is ignored).
pub fn on_change(f: impl Fn() + Send + Sync + 'static) {
    let _ = ON_CHANGE.set(Box::new(f));
}

/// Why [`publish_if`] didn't apply a change.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// The scene moved on since the revision the caller read: read it again.
    Stale,
    Invalid(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Stale => f.write_str("the scene changed meanwhile"),
            Refused::Invalid(m) => f.write_str(m),
        }
    }
}

fn publish_at(at: Option<u64>, e: &Edit) -> Result<Scene, Refused> {
    let (scene, changed) = {
        let mut g = lock();
        let s = g.get_or_insert_with(Scene::default);
        if at.is_some_and(|r| r != s.revision) {
            return Err(Refused::Stale);
        }
        let before = s.revision;
        s.apply(e).map_err(Refused::Invalid)?;
        (s.clone(), s.revision != before)
    };
    if changed && let Some(f) = ON_CHANGE.get() {
        f();
    }
    Ok(scene)
}

/// Applies a change a client made.
pub fn publish(e: &Edit) -> Result<Scene, String> {
    publish_at(None, e).map_err(|r| r.to_string())
}

/// Applies a change the window made (a drag, a key) to the scene as it read it at `revision`:
/// refused as [`Refused::Stale`] when a client's change landed since, which the window then
/// follows instead of overwriting.
pub fn publish_if(revision: u64, e: &Edit) -> Result<Scene, Refused> {
    publish_at(Some(revision), e)
}

/// What a `scene_set` changes about the scene's devices, resolved by the dispatcher against the
/// backends' real devices (`scene_layout`): the list as UDIDs and where members stand.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Placing {
    pub members: Option<Vec<String>>,
    pub positions: BTreeMap<String, [f32; 2]>,
}

/// `device`: the UDID the call's `device` resolved to (the dispatcher resolves it against the
/// backends' real devices; a name or `booted` is never stored).
pub fn call(method: &str, p: &Value, device: Option<String>) -> Result<Value, String> {
    call_placing(method, p, device, Placing::default())
}

pub(crate) fn call_placing(method: &str, p: &Value, device: Option<String>, placing: Placing) -> Result<Value, String> {
    match method {
        "scene_get" => Ok(snapshot().to_json()),
        "scene_set" => {
            let mut e = edit(p)?;
            e.device = device;
            e.members = placing.members;
            e.positions = placing.positions;
            publish(&e).map(|s| s.to_json())
        }
        other => Err(format!("unknown scene method `{other}`")),
    }
}

/// Whether `p` changes a device of its own (`flip`, `spin`, `hinge` or a position): the call then
/// names one, to resolve.
pub(crate) fn turns_device(p: &Value) -> bool {
    ["flip", "spin", "hinge", "x_mm", "z_mm"].iter().any(|k| p.get(k).is_some_and(|v| !v.is_null()))
}

/// A finite number parameter: absent or null is `None`.
pub(crate) fn num(p: &Value, key: &str) -> Result<Option<f32>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_f64().filter(|n| n.is_finite()).map(|n| Some(n as f32)).ok_or_else(|| format!("`{key}` must be a number, not {v}")),
    }
}

/// A whole number parameter: absent or null is `None`.
fn whole(p: &Value, key: &str) -> Result<Option<i64>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_i64().map(Some).ok_or_else(|| format!("`{key}` must be a whole number, not {v}")),
    }
}

/// A number parameter within `lo..=hi`: refused past it, as the studio's are, never clamped silently.
fn num_in(p: &Value, key: &str, (lo, hi): (f32, f32)) -> Result<Option<f32>, String> {
    match num(p, key)? {
        Some(n) if !(lo..=hi).contains(&n) => Err(format!("`{key}` is a number from {lo} to {hi}, not {n}")),
        n => Ok(n),
    }
}

pub(crate) fn edit(p: &Value) -> Result<Edit, String> {
    use sim_body::scene::camera::{LENS_MAX_MM, LENS_MIN_MM, ZOOM_LIMIT};
    let view = match str_param(p, "view") {
        None => None,
        Some(v) => Some(View::parse(v).ok_or_else(|| {
            let names: Vec<&str> = View::ALL.iter().map(|v| v.name()).collect();
            format!("unknown view `{v}`; the views are {}", names.join(", "))
        })?),
    };
    let duration_ms = match whole(p, "duration_ms")? {
        None => None,
        Some(d) => Some(u32::try_from(d).map_err(|_| "`duration_ms` must not be negative".to_owned())?),
    };
    Ok(Edit {
        reset: opt_bool(p, "reset")?.unwrap_or(false),
        view,
        yaw: num(p, "yaw")?,
        pitch: num(p, "pitch")?,
        zoom: num_in(p, "zoom", (-ZOOM_LIMIT, ZOOM_LIMIT))?,
        pan_x: num(p, "pan_x")?,
        pan_y: num(p, "pan_y")?,
        one_to_one: num(p, "one_to_one")?,
        lens_mm: num_in(p, "lens_mm", (LENS_MIN_MM, LENS_MAX_MM))?,
        focus: sim_body::scene::parse_focus(str_param(p, "focus"), num(p, "focus_mm")?.map(f64::from))?,
        f_number: num(p, "f_number")?,
        device: None,
        members: None,
        layout: str_param(p, "layout").map(Layout::parse_or_explain).transpose()?,
        positions: BTreeMap::new(),
        flip: opt_bool(p, "flip")?,
        spin: whole(p, "spin")?,
        hinge: num(p, "hinge")?,
        studio: match p.get("studio").filter(|v| !v.is_null()) {
            Some(v) => sim_body::scene::StudioEdit::parse(v)?,
            None => sim_body::scene::StudioEdit::default(),
        },
        duration_ms,
        ease: str_param(p, "ease").map(Ease::parse_or_explain).transpose()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A call whose `device` is already a UDID (resolving is the dispatcher's, tested in `methods`).
    fn run(method: &str, p: &Value) -> Result<Value, String> {
        call(method, p, p["device"].as_str().map(str::to_owned))
    }

    fn fresh() -> MutexGuard<'static, ()> {
        let g = TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // A reset leaves the revision counting, so a test compares against the one it started at.
        run("scene_set", &json!({"reset": true})).expect("reset");
        g
    }

    #[test]
    fn the_lens_is_set_by_name_or_distance_and_refused_when_unclear() {
        let _g = fresh();
        let set = run("scene_set", &json!({"lens_mm": 85, "focus": "device", "f_number": 2})).expect("set");
        assert_eq!(
            (set["camera"]["lens_mm"].clone(), set["camera"]["focus"].clone(), set["camera"]["f_number"].clone()),
            (json!(85.0), json!("device"), json!(2.0))
        );
        let set = run("scene_set", &json!({"focus_mm": 300, "f_number": 0})).expect("set");
        assert_eq!((set["camera"]["focus"].clone(), set["camera"]["f_number"].clone()), (json!(300.0), Value::Null));
        for (p, want) in [
            (json!({"focus": "screen", "focus_mm": 10}), "not both"),
            (json!({"focus": "sky"}), "unknown focus"),
            (json!({"f_number": -2}), "pinhole"),
            (json!({"lens_mm": "long"}), "number"),
        ] {
            let e = run("scene_set", &p).expect_err("refused");
            assert!(e.contains(want), "{p}: {e}");
        }
        assert_eq!(snapshot().camera.focus, sim_body::scene::Focus::at_mm(300.0), "a refusal changes nothing");
    }

    #[test]
    fn set_then_get_round_trips() {
        let _g = fresh();
        let set = run("scene_set", &json!({"view": "side", "zoom": 1.0, "device": "A", "flip": true, "spin": 3})).expect("set");
        assert_eq!(run("scene_get", &json!({})).expect("get"), set);
        assert_eq!(set["camera"]["yaw"], 105.0);
        assert_eq!(set["camera"]["zoom"], 1.0);
        assert_eq!(set["devices"]["A"], json!({"flip": true, "spin": 3}));
    }

    #[test]
    fn a_camera_value_past_its_limit_is_refused_not_clamped() {
        let _g = fresh();
        for (p, key) in [(json!({"zoom": 5}), "zoom"), (json!({"lens_mm": 5000}), "lens_mm")] {
            let e = run("scene_set", &p).expect_err("past the limit");
            assert!(e.contains(key) && e.contains("from"), "{e}");
        }
        let ok = run("scene_set", &json!({"zoom": 2, "lens_mm": 400})).expect("the limits themselves are fine");
        assert_eq!(ok["camera"]["zoom"], 2.0);
    }

    #[test]
    fn the_studio_light_is_set_kept_and_reset() {
        let _g = fresh();
        let set = run("scene_set", &json!({"studio": {"key": 0.5, "key_yaw": 40}, "duration_ms": 300})).expect("set");
        assert_eq!(set["studio"]["key"], 0.5);
        assert_eq!(set["studio"]["fill"], 1.0);
        assert_eq!(snapshot().studio.key_yaw, 40.0);
        let e = run("scene_set", &json!({"studio": {"rim": 5}})).expect_err("past the limit");
        assert!(e.contains("studio.rim"), "{e}");
        assert_eq!(snapshot().studio.rim, 1.0, "a refusal changes nothing");
        run("scene_set", &json!({"reset": true})).expect("reset");
        assert_eq!(snapshot().studio, sim_body::scene::Studio::default());
    }

    #[test]
    fn a_follower_sees_each_change_in_the_revision() {
        let _g = fresh();
        let before = revision();
        run("scene_set", &json!({"yaw": 40})).expect("set");
        assert_eq!(revision(), before + 1);
        run("scene_set", &json!({"yaw": 40})).expect("same again");
        assert_eq!(revision(), before + 1, "nothing changed");
        assert_eq!(snapshot().camera.yaw, 40.0);
    }

    #[test]
    fn a_change_carries_its_ease() {
        let _g = fresh();
        let set = run("scene_set", &json!({"yaw": 12, "duration_ms": 600, "ease": "out-cubic"})).expect("set");
        assert_eq!((set["ease"].clone(), set["duration_ms"].clone()), (json!("out_cubic"), json!(600)));
        assert_eq!(snapshot().ease, Some(Ease::OutCubic));
    }

    #[test]
    fn publish_is_the_same_state() {
        let _g = fresh();
        publish(&udid_turn()).expect("publish");
        assert_eq!(run("scene_get", &json!({})).expect("get")["devices"]["W"]["spin"], 1);
    }

    fn udid_turn() -> Edit {
        Edit { device: Some("W".into()), spin: Some(1), ..Edit::default() }
    }

    #[test]
    fn bad_parameters_say_which() {
        let _g = fresh();
        let before = snapshot();
        for (p, want) in [
            (json!({"view": "top"}), "the views are"),
            (json!({"yaw": 1, "ease": "bounce"}), "the eases are"),
            (json!({"yaw": "left"}), "`yaw` must be a number"),
            (json!({"spin": 1.5, "device": "A"}), "`spin` must be a whole number"),
            (json!({"flip": "yes", "device": "A"}), "`flip` must be true or false"),
            (json!({"spin": 1}), "say which one"),
            (json!({"duration_ms": -5}), "must not be negative"),
            (json!({"duration_ms": 99999}), "at most"),
        ] {
            let e = run("scene_set", &p).expect_err("refused");
            assert!(e.contains(want), "{p}: {e}");
        }
        assert_eq!(snapshot(), before, "nothing changed");
    }

    #[test]
    fn a_write_back_against_an_old_revision_is_refused_and_changes_nothing() {
        let _g = fresh();
        let read = revision();
        run("scene_set", &json!({"yaw": 90})).expect("a client's change lands first");
        let stale = publish_if(read, &Edit { yaw: Some(10.0), ..Edit::default() });
        assert_eq!(stale, Err(Refused::Stale));
        assert_eq!(snapshot().camera.yaw, 90.0);
        assert!(publish_if(revision(), &Edit { yaw: Some(10.0), ..Edit::default() }).is_ok());
        assert_eq!(snapshot().camera.yaw, 10.0);
    }

    #[test]
    fn a_device_turn_needs_a_resolved_device() {
        let _g = fresh();
        assert!(turns_device(&json!({"device": "x", "flip": true})) && !turns_device(&json!({"device": "x", "flip": null})));
        let e = call("scene_set", &json!({"flip": true}), None).expect_err("no device");
        assert!(e.contains("say which one"), "{e}");
        let set = call("scene_set", &json!({"flip": true}), Some("UDID-1".into())).expect("set");
        assert_eq!(set["devices"]["UDID-1"]["flip"], true, "what the dispatcher resolved is what is stored");
    }

    #[test]
    fn a_change_wakes_the_window_and_a_no_op_does_not() {
        use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
        static WOKEN: AtomicUsize = AtomicUsize::new(0);
        let _g = fresh();
        on_change(|| {
            WOKEN.fetch_add(1, Relaxed);
        });
        let before = WOKEN.load(Relaxed);
        run("scene_set", &json!({"yaw": 77})).expect("set");
        assert_eq!(WOKEN.load(Relaxed), before + 1);
        run("scene_set", &json!({"yaw": 77})).expect("same again");
        assert_eq!(WOKEN.load(Relaxed), before + 1, "nothing changed: nothing to draw");
        assert!(run("scene_set", &json!({"yaw": "left"})).is_err());
        assert_eq!(WOKEN.load(Relaxed), before + 1, "a refused call wakes nobody");
    }
}
