use super::*;
use crate::methods::dispatch;

fn session() -> Session {
    session_with_avds(&[]).0
}

/// A session whose AVD home holds the named AVDs: a dry run refuses a device that doesn't resolve.
/// The directory goes with the guard.
fn session_with_avds(names: &[&str]) -> (Session, sim_core::scratch::Scratch) {
    let root = sim_core::scratch::Scratch::new("sa-play");
    std::fs::create_dir_all(root.join("avd")).expect("avd home");
    for name in names {
        std::fs::write(root.join("avd").join(format!("{name}.ini")), "").expect("pointer");
    }
    let s = Session::with_android(sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") }));
    (s, root)
}

/// The scene and the run are the process's: a test takes both, and starts from the default scene.
fn fresh() -> MutexGuard<'static, ()> {
    let g = crate::scene::TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    *run_lock() = None;
    crate::scene::call("scene_set", &json!({"reset": true}), None).expect("reset");
    g
}

#[test]
fn a_call_needs_a_script_or_a_demo_and_not_both() {
    crate::table::register_table();
    let _g = fresh();
    let mut s = session();
    let e = dispatch(&mut s, "scene_play", &json!({})).expect_err("none");
    assert!(e.contains("give a `script` or a `demo`") && e.contains("foldable_tour"), "{e}");
    let e = dispatch(&mut s, "scene_play", &json!({"demo": "phone_tour", "script": [{"yaw": 1}]})).expect_err("both");
    assert!(e.contains("not both"), "{e}");
    let e = dispatch(&mut s, "scene_play", &json!({"demo": "nope"})).expect_err("unknown");
    assert!(e.contains("unknown demo `nope`"), "{e}");
    let e = dispatch(&mut s, "scene_play", &json!({"script": [{"flip": true}]})).expect_err("no device");
    assert!(e.contains("step 1:") && e.contains("are for a device"), "{e}");
    let e = dispatch(&mut s, "scene_play", &json!({"script": "{nope"})).expect_err("bad json");
    assert!(e.contains("not JSON"), "{e}");
}

#[test]
fn a_dry_run_returns_the_timeline_and_changes_nothing() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, _root) = session_with_avds(&["fold"]);
    let before = crate::scene::snapshot();
    let out = dispatch(&mut s, "scene_play", &json!({"demo": "foldable_tour", "device": "fold", "dry_run": true})).expect("dry");
    assert_eq!(out["state"], "planned");
    assert_eq!(out["devices"], json!(["fold"]));
    let t = out["timeline"].as_array().expect("timeline");
    assert_eq!(t.len() as u64, out["calls"].as_u64().expect("calls"));
    assert_eq!(t[0]["at_ms"], 0);
    assert_eq!(crate::scene::snapshot(), before);
    // The same call plans the same way.
    assert_eq!(out, dispatch(&mut s, "scene_play", &json!({"demo": "foldable_tour", "device": "fold", "dry_run": true})).expect("again"));
}

#[test]
fn a_dry_run_refuses_a_device_that_does_not_exist() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, _root) = session_with_avds(&["fold"]);
    let e = dispatch(&mut s, "scene_play", &json!({"demo": "foldable_tour", "device": "ghost", "dry_run": true})).expect_err("no device");
    assert!(e.contains("device `ghost`"), "{e}");
}

#[test]
fn a_script_plays_on_its_clock_and_leaves_the_scene_where_it_ends() {
    crate::table::register_table();
    let _g = fresh();
    let mut s = session();
    let script = json!([
        {"view": "front", "duration_ms": 40},
        {"yaw": 60, "duration_ms": 40},
        {"zoom": 1, "with_previous": true, "duration_ms": 40},
    ]);
    let started = Instant::now();
    let out = dispatch(&mut s, "scene_play", &json!({"script": script})).expect("play");
    assert!(started.elapsed() >= Duration::from_millis(80), "waited out the timeline");
    assert_eq!((out["state"].as_str(), out["played"].as_u64()), (Some("finished"), Some(3)));
    let scene = crate::scene::snapshot();
    assert_eq!((scene.camera.yaw, scene.camera.zoom), (60.0, 1.0));
    assert_eq!(scene.duration_ms, Some(40));
    assert_eq!(status(), json!({"running": false}), "the run is over");
}

#[test]
fn a_run_can_be_watched_and_stopped_and_only_one_runs() {
    crate::table::register_table();
    let _g = fresh();
    let player = std::thread::spawn(|| {
        let mut s = session();
        dispatch(&mut s, "scene_play", &json!({"script": [{"yaw": 10, "duration_ms": 10}, {"wait_ms": 8000}, {"yaw": 20}]}))
    });
    let mut s = session();
    let seen = loop {
        let st = status();
        if st["running"] == true && st["done"].as_u64() == Some(1) {
            break st;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!((seen["steps"].as_u64(), seen["total_ms"].as_u64()), (Some(3), Some(9010)));
    let e = dispatch(&mut s, "scene_play", &json!({"script": [{"yaw": 1}]})).expect_err("second");
    assert!(e.contains("is running"), "{e}");
    assert_eq!(dispatch(&mut s, "scene_play", &json!({"stop": true})).expect("stop")["stopped"], true);
    let out = player.join().expect("player").expect("stopped run");
    assert_eq!((out["state"].as_str(), out["played"].as_u64()), (Some("stopped"), Some(1)));
    assert_eq!(crate::scene::snapshot().camera.yaw, 10.0, "the scene stays where it was");
    assert_eq!(dispatch(&mut s, "scene_play", &json!({"stop": true})).expect("none")["stopped"], false);
}

#[test]
fn a_step_that_fails_names_itself_and_ends_the_run() {
    crate::table::register_table();
    let _g = fresh();
    let mut s = session();
    let e = dispatch(
        &mut s,
        "scene_play",
        &json!({"script": [{"yaw": 5, "duration_ms": 1}, {"flip": true, "device": "x1"}], "platform": "android"}),
    )
    .expect_err("no such device");
    assert!(e.starts_with("step 2:") && e.contains("no device matches"), "{e}");
    assert_eq!(status(), json!({"running": false}), "a failed run is over");
}

#[test]
fn a_run_started_after_a_stop_is_the_one_status_and_stop_see() {
    crate::table::register_table();
    let _g = fresh();
    let long = json!({"script": [{"yaw": 10, "duration_ms": 10}, {"wait_ms": 8000}]});
    let spawn = |v: Value| {
        std::thread::spawn(move || {
            let mut s = session();
            dispatch(&mut s, "scene_play", &v)
        })
    };
    let wait_done = |n: u64| {
        while !(status()["running"] == true && status()["done"].as_u64() == Some(n)) {
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let a = spawn(long.clone());
    wait_done(1);
    let mut s = session();
    dispatch(&mut s, "scene_play", &json!({"stop": true})).expect("stop");
    // B starts at once; A must end on its own token, not carry on under B's.
    let b = spawn(long);
    let a_out = a.join().expect("a").expect("a stopped");
    assert_eq!(a_out["state"], "stopped");
    wait_done(1);
    assert_eq!(status()["running"], true, "B is still on after A ended");
    let e = dispatch(&mut s, "scene_play", &json!({"script": [{"yaw": 1}]})).expect_err("third");
    assert!(e.contains("is running"), "{e}");
    dispatch(&mut s, "scene_play", &json!({"stop": true})).expect("stop b");
    assert_eq!(b.join().expect("b").expect("b stopped")["state"], "stopped");
    assert_eq!(status(), json!({"running": false}));
}

/// #2157: a dry run lists a step's studio, environment and finish as calls of their own methods.
#[test]
fn a_dry_run_lists_the_light_and_the_look_as_their_own_calls() {
    crate::table::register_table();
    let _g = fresh();
    let (mut s, _root) = session_with_avds(&["d"]);
    let script = json!({"device": "d", "steps": [
        {"studio": {"key": 0.2}, "duration_ms": 500},
        {"environment": {"name": "forest"}, "finish": "#336699"},
    ]});
    let out = dispatch(&mut s, "scene_play", &json!({"script": script, "dry_run": true})).expect("dry");
    let methods: Vec<&str> = out["timeline"].as_array().expect("timeline").iter().map(|c| c["method"].as_str().expect("method")).collect();
    assert_eq!(methods, ["scene_set", "environment", "device_finish"]);
    assert_eq!(out["timeline"][1]["at_ms"], 500);
    assert_eq!(out["timeline"][2]["set"]["finish"], "#336699");
}

/// #2157: the keys a step may give `environment` and `finish` are those methods' parameters.
#[test]
fn the_step_keys_are_the_methods_parameters() {
    use sim_body::scene::timeline::{DEVICE_FINISH, DEVICE_FINISH_KEYS, ENVIRONMENT, ENVIRONMENT_KEYS};
    for (method, keys) in [(ENVIRONMENT, ENVIRONMENT_KEYS), (DEVICE_FINISH, DEVICE_FINISH_KEYS)] {
        let schema = crate::input_schema(method).expect("schema");
        let mut have: Vec<&str> = schema["properties"].as_object().expect("properties").keys().map(String::as_str).collect();
        let mut want = keys.to_vec();
        have.sort_unstable();
        want.sort_unstable();
        assert_eq!(have, want, "{method}");
    }
}
