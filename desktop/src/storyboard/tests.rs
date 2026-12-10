use std::time::Duration;

use rune::{Env, Runtime};

use super::*;

const TOUR: &str = r#"{"name": "t", "steps": [
    {"view": "front", "duration_ms": 600},
    {"yaw": 80, "pitch": 20, "duration_ms": 1000},
    {"flip": true, "duration_ms": 800, "with_previous": true},
    {"wait_ms": 200},
    {"studio": {"key": 3}, "environment": {"name": "forest"}, "duration_ms": 400}
]}"#;

fn plan(text: &str) -> Plan {
    timeline::plan(&script::load(text).expect("loads"), Some(DEVICE)).expect("plans")
}

/// The events one lane holds, as `(start_ms, end_ms, text)`.
fn lane(data: &Data, track: Track) -> Vec<(u64, u64, String)> {
    data.items(track).expect("a lane of events").items.iter().map(|i| (i.t / 1_000_000, i.end / 1_000_000, i.text.clone())).collect()
}

#[test]
fn each_step_is_a_bar_on_the_lane_of_what_it_changes() {
    let data = lane_data(&plan(TOUR));
    let camera = lane(&data, CAMERA);
    assert_eq!(camera.len(), 2, "the preset and the yaw-pitch move: {camera:?}");
    assert_eq!((camera[0].0, camera[0].1), (0, 600));
    assert!(camera[0].2.starts_with("step 1") && camera[0].2.contains("view=front"), "{camera:?}");
    assert_eq!((camera[1].0, camera[1].1), (600, 1600));
    assert!(camera[1].2.contains("yaw=80") && camera[1].2.contains("pitch=20"), "{camera:?}");
    // The flip starts with the move before it.
    let device = lane(&data, DEVICE_LANE);
    assert_eq!((device[0].0, device[0].1), (600, 1400));
    assert!(device[0].2.contains("flip=true"), "{device:?}");
    // The studio light is a bar, the backdrop a point, both on Look.
    let look = lane(&data, LOOK);
    assert_eq!(look.len(), 2, "{look:?}");
    assert!(look.iter().any(|l| l.2.contains("studio") && (l.0, l.1) == (1600, 2000)), "{look:?}");
    assert!(look.iter().any(|l| l.2.contains("environment=forest") && l.0 == l.1), "{look:?}");
    // A pause is on its own lane, over its span.
    let pauses = lane(&data, PAUSES);
    assert_eq!(pauses.len(), 1);
    assert_eq!((pauses[0].0, pauses[0].1), (1400, 1600));
    assert!(pauses[0].2.contains("pause"), "{pauses:?}");
}

#[test]
fn a_step_that_changes_two_things_is_on_both_lanes_with_its_own_args() {
    let data = lane_data(&plan(r#"[{"yaw": 10, "flip": true, "duration_ms": 500}]"#));
    let (c, d) = (lane(&data, CAMERA), lane(&data, DEVICE_LANE));
    assert!(c[0].2.contains("yaw=10") && !c[0].2.contains("flip"), "{c:?}");
    assert!(d[0].2.contains("flip=true") && !d[0].2.contains("yaw"), "{d:?}");
    assert!(lane(&data, PAUSES).is_empty());
}

#[test]
fn the_step_at_a_time_is_the_last_one_started() {
    let p = plan(TOUR);
    assert_eq!(p.spans, [(0, 600), (600, 1600), (600, 1400), (1400, 1600), (1600, 2000)]);
    assert_eq!(step_at(&p.spans, 0), Some(0));
    assert_eq!(step_at(&p.spans, 599), Some(0));
    assert_eq!(step_at(&p.spans, 600), Some(2), "the later of two that start together");
    assert_eq!(step_at(&p.spans, 1500), Some(3));
    assert_eq!(step_at(&p.spans, 9999), Some(4), "past the end, the last");
    assert_eq!(step_at(&[(500, 900)], 100), None, "before the first starts");
}

#[test]
fn the_pose_at_a_time_follows_the_plan() {
    let p = plan(TOUR);
    let start = pose_at(&p, 0).expect("pose");
    let end = pose_at(&p, 3000).expect("pose");
    assert!((end.camera.yaw.to_degrees() - 80.0).abs() < 1e-3, "rests on the yaw step's target");
    assert!((end.camera.pitch.to_degrees() - 20.0).abs() < 1e-3);
    assert_eq!(end.studio.key, 3.0);
    let mid = pose_at(&p, 1100).expect("pose").camera.yaw.to_degrees();
    let (from, to) = (pose_at(&p, 600).expect("pose").camera.yaw.to_degrees(), 80.0);
    assert!(mid > from.min(to) && mid < from.max(to), "{from} < {mid} < {to}");
    assert_eq!(pose_at(&p, 1100), pose_at(&p, 1100), "the same time is the same scene");
    assert_ne!(start.camera, end.camera);
    assert!(end.turn.flip.abs() > 3.0, "the flip is a half turn: {:?}", end.turn);
}

#[test]
fn set_camera_writes_the_pose_into_the_step_and_drops_its_preset() {
    let pose = CameraPose { yaw: 33.333, pitch: -12.0, zoom: 0.5, pan: [0.1, -0.2], ..CameraPose::default() };
    let out = set_camera(TOUR, 0, &pose).expect("sets");
    let v: Value = serde_json::from_str(&out).expect("JSON");
    let s0 = &v["steps"][0];
    assert_eq!(s0["yaw"], json!(33.33));
    assert_eq!(
        (s0["pitch"].as_f64(), s0["zoom"].as_f64(), s0["pan_x"].as_f64(), s0["pan_y"].as_f64()),
        (Some(-12.0), Some(0.5), Some(0.1), Some(-0.2))
    );
    assert!(s0.get("view").is_none(), "the preset the pose replaces");
    assert_eq!(s0["duration_ms"], 600);
    assert_eq!(v["steps"][1], serde_json::from_str::<Value>(TOUR).unwrap()["steps"][1], "other steps are as they were");
    assert_eq!(v["name"], "t");
    // The result is still a script, and a bare list of steps stays one.
    assert!(script::load(&out).is_ok());
    let bare = set_camera(r#"[{"flip": true}, {"zoom": 1}]"#, 1, &pose).expect("sets");
    assert!(serde_json::from_str::<Value>(&bare).unwrap().is_array());
}

#[test]
fn set_camera_refuses_a_pause_a_missing_step_and_text_that_isnt_a_script() {
    let pose = CameraPose::default();
    assert!(set_camera(TOUR, 3, &pose).expect_err("a pause").contains("pause"));
    assert!(set_camera(TOUR, 9, &pose).expect_err("no step").contains("no step 10"));
    assert!(set_camera("{", 0, &pose).expect_err("not JSON").contains("not JSON"));
    assert!(set_camera(r#"{"name": "x"}"#, 0, &pose).expect_err("no steps").contains("steps"));
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("simee-storyboard-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    dir.join("script.json")
}

#[test]
fn a_changed_file_is_read_again_keeping_the_playhead_and_a_broken_one_keeps_the_last() {
    let path = temp("watch");
    std::fs::write(&path, TOUR).expect("write");
    let mut sb = State::default();
    sb.open(&path);
    assert_eq!(sb.doc.as_ref().map(|d| d.plan.steps), Some(5));
    sb.doc.as_mut().unwrap().cursor.seek(1_000_000_000);
    assert!(!sb.watch(10.0), "nothing changed");
    assert!(!sb.watch(10.1), "and not looked at again within the interval");
    // An edit: a step added (a longer file, so its size says so whatever the clock's grain).
    let edited = TOUR.replace(r#"{"wait_ms": 200},"#, r#"{"wait_ms": 200}, {"zoom": 2, "duration_ms": 100},"#);
    std::fs::write(&path, &edited).expect("write");
    assert!(sb.watch(11.0), "the pane redraws");
    let d = sb.doc.as_ref().expect("loaded");
    assert_eq!(d.plan.steps, 6, "the edit shows");
    assert_eq!(d.cursor.t_ns, 1_000_000_000, "the playhead stays");
    assert_eq!(sb.error, None);
    // Half an edit: named, and the last good script stays.
    std::fs::write(&path, "{\"steps\": [").expect("write");
    assert!(sb.watch(12.0));
    assert!(sb.error.as_deref().is_some_and(|e| e.contains("not JSON")), "{:?}", sb.error);
    assert_eq!(sb.doc.as_ref().map(|d| d.plan.steps), Some(6));
    std::fs::write(&path, TOUR).expect("write");
    assert!(sb.watch(13.0));
    assert_eq!((sb.error.clone(), sb.doc.as_ref().map(|d| d.plan.steps)), (None, Some(5)));
    // A file that goes away is said.
    std::fs::remove_file(&path).expect("remove");
    assert!(sb.watch(14.0));
    assert!(sb.error.as_deref().is_some_and(|e| e.contains("Can't read")), "{:?}", sb.error);
}

#[test]
fn set_camera_from_the_view_edits_the_file_and_the_reload_shows_it() {
    let path = temp("set");
    std::fs::write(&path, TOUR).expect("write");
    let mut sb = State::default();
    sb.open(&path);
    sb.doc.as_mut().unwrap().cursor.seek(700_000_000);
    let pose = CameraPose { yaw: 45.0, pitch: 5.0, zoom: 1.0, pan: [0.0, 0.0], ..CameraPose::default() };
    assert_eq!(sb.step(), Some(2), "the flip started last");
    sb.doc.as_mut().unwrap().cursor.seek(650_000_000);
    sb.set_camera(&pose);
    // Step 3 is the flip: it has a camera now too, and the plan has it.
    assert_eq!(sb.note.as_deref(), Some("Step 3: camera set from the view"));
    let text = std::fs::read_to_string(&path).expect("read");
    assert!(text.contains("\"yaw\": 45.0"), "{text}");
    let end = pose_at(&sb.doc.as_ref().unwrap().plan, 5000).expect("pose");
    assert!((end.camera.yaw.to_degrees() - 80.0).abs() < 1e-3 || (end.camera.yaw.to_degrees() - 45.0).abs() < 1e-3);
    sb.doc.as_mut().unwrap().cursor.seek(1_450_000_000);
    sb.set_camera(&pose);
    assert!(sb.note.as_deref().is_some_and(|n| n.contains("pause")), "{:?}", sb.note);
}

#[test]
fn stepping_moves_the_playhead_to_the_start_of_the_next_and_previous_step() {
    let mut sb = State::default();
    sb.put(TOUR);
    let t = |sb: &State| sb.doc.as_ref().unwrap().cursor.t_ns / 1_000_000;
    sb.step_by(1);
    assert_eq!(t(&sb), 600, "from step 1");
    sb.step_by(1);
    assert_eq!(t(&sb), 1400, "steps that start together are one stop");
    sb.step_by(1);
    assert_eq!(t(&sb), 1600);
    sb.step_by(-1);
    assert_eq!(t(&sb), 1400);
    sb.step_by(-1);
    assert_eq!(t(&sb), 600);
    sb.step_by(-9);
    assert_eq!(t(&sb), 0);
    sb.step_by(9);
    assert_eq!(t(&sb), 1600, "the last stays the last");
}

// ----- in the window -----------------------------------------------------------------------------

fn window() -> Runtime<crate::State> {
    let mut s = crate::init();
    scrub_scene(&mut s);
    let mut rt = Runtime::new(s, crate::view::view, (1340.0, 870.0), Env::new(true, 2.0));
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    rt
}

#[test]
fn the_pane_shows_the_four_lanes_the_transport_and_the_step_under_the_playhead() {
    let rt = window();
    for key in ["panel-storyboard", "storyboard-play", "storyboard-time", "storyboard-set-camera", crate::timeline::LANES_KEY] {
        assert!(rt.find(key).is_some(), "{key} is on screen");
    }
    for track in SHOWN {
        assert!(rt.find(&crate::timeline::label_key(track)).is_some(), "{track:?}");
    }
    for track in hidden() {
        assert!(rt.find(&crate::timeline::label_key(track)).is_none(), "{track:?} isn't one of the lanes");
        assert!(rt.find(&crate::timeline::hidden_key(track)).is_none(), "and has no chip");
    }
    assert!(rt.state.storyboard.step().is_some());
}

#[test]
fn scrubbing_the_ruler_puts_the_scene_at_that_time_on_the_view() {
    let mut rt = window();
    let [x, y, ..] = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(crate::timeline::LANES_KEY)).expect("lanes").rect;
    let at = |rt: &Runtime<crate::State>, ms: u64| x + rt.state.storyboard.doc.as_ref().unwrap().timeline.view.x_of(ms * 1_000_000);
    let yaw = |rt: &Runtime<crate::State>| rt.state.scene.view3d.view.camera.target().yaw.to_degrees();
    let before = yaw(&rt);
    let px = at(&rt, 1500);
    rt.pointer_down(px, y + 4.0);
    rt.pointer_up(px, y + 4.0);
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    let t = rt.state.storyboard.doc.as_ref().unwrap().cursor.t_ns / 1_000_000;
    assert!(t.abs_diff(1500) < 60, "{t}");
    assert!(sync_view(&mut rt.state), "the scene at the new time goes on the view");
    let want = pose_at(&rt.state.storyboard.doc.as_ref().unwrap().plan, t).expect("pose");
    assert_eq!(rt.state.scene.view3d.view.camera.target(), want.camera);
    assert_ne!(yaw(&rt), before, "it moved");
    assert!(!sync_view(&mut rt.state), "and isn't put there again while nothing moves");
}

#[test]
fn play_moves_the_playhead_and_stops_at_the_end() {
    let mut rt = window();
    rt.state.storyboard.doc.as_mut().unwrap().cursor.seek(0);
    let (x, y) = rt.find("storyboard-play").expect("play");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.storyboard.doc.as_ref().unwrap().cursor.playing);
    let c = &mut rt.state.storyboard.doc.as_mut().unwrap().cursor;
    assert!(c.advance(Duration::from_millis(500).as_nanos() as u64));
    assert_eq!(c.t_ns, 500_000_000);
    assert!(c.advance(Duration::from_secs(60).as_nanos() as u64));
    assert!(!c.playing && c.t_ns == c.duration_ns(), "it stops at the end of the script");
}
