//! The 3D view's scene (#156): `scene_get` and `scene_set`. The API owns the scene state, one
//! per process (the desktop window serves the API in its own process, so its scene is the one a
//! client sets); the window draws what it says and writes its own gestures back through
//! [`publish`]. The state and its rules are `sim_core::scene`.

use std::sync::{Mutex, MutexGuard};

use serde_json::Value;
use sim_core::scene::{Edit, Scene, View};

use crate::params::{opt_bool, str_param};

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

/// Applies a change the window itself made (a drag, a key) so the state stays the API's.
pub fn publish(e: &Edit) -> Result<Scene, String> {
    let mut g = lock();
    let s = g.get_or_insert_with(Scene::default);
    s.apply(e)?;
    Ok(s.clone())
}

pub fn call(method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "scene_get" => Ok(snapshot().to_json()),
        "scene_set" => publish(&edit(p)?).map(|s| s.to_json()),
        other => Err(format!("unknown scene method `{other}`")),
    }
}

/// A finite number parameter: absent or null is `None`.
fn num(p: &Value, key: &str) -> Result<Option<f32>, String> {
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

fn edit(p: &Value) -> Result<Edit, String> {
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
        zoom: num(p, "zoom")?,
        pan_x: num(p, "pan_x")?,
        pan_y: num(p, "pan_y")?,
        one_to_one: num(p, "one_to_one")?,
        device: str_param(p, "udid").map(str::to_owned),
        flip: opt_bool(p, "flip")?,
        spin: whole(p, "spin")?,
        duration_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The state is the process's: tests that set it take this, and start from the default.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    fn fresh() -> MutexGuard<'static, ()> {
        let g = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // A reset leaves the revision counting, so a test compares against the one it started at.
        call("scene_set", &json!({"reset": true})).expect("reset");
        g
    }

    #[test]
    fn set_then_get_round_trips() {
        let _g = fresh();
        let set = call("scene_set", &json!({"view": "side", "zoom": 1.0, "udid": "A", "flip": true, "spin": 3})).expect("set");
        assert_eq!(call("scene_get", &json!({})).expect("get"), set);
        assert_eq!(set["camera"]["yaw"], 105.0);
        assert_eq!(set["camera"]["zoom"], 1.0);
        assert_eq!(set["devices"]["A"], json!({"flip": true, "spin": 3}));
    }

    #[test]
    fn a_follower_sees_each_change_in_the_revision() {
        let _g = fresh();
        let before = revision();
        call("scene_set", &json!({"yaw": 40})).expect("set");
        assert_eq!(revision(), before + 1);
        call("scene_set", &json!({"yaw": 40})).expect("same again");
        assert_eq!(revision(), before + 1, "nothing changed");
        assert_eq!(snapshot().camera.yaw, 40.0);
    }

    #[test]
    fn publish_is_the_same_state() {
        let _g = fresh();
        publish(&udid_turn()).expect("publish");
        assert_eq!(call("scene_get", &json!({})).expect("get")["devices"]["W"]["spin"], 1);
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
            (json!({"yaw": "left"}), "`yaw` must be a number"),
            (json!({"spin": 1.5, "udid": "A"}), "`spin` must be a whole number"),
            (json!({"flip": "yes", "udid": "A"}), "`flip` must be true or false"),
            (json!({"spin": 1}), "say which one"),
            (json!({"duration_ms": -5}), "must not be negative"),
            (json!({"duration_ms": 99999}), "at most"),
        ] {
            let e = call("scene_set", &p).expect_err("refused");
            assert!(e.contains(want), "{p}: {e}");
        }
        assert_eq!(snapshot(), before, "nothing changed");
    }
}
