//! `simee-api-engine`'s `ios::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use sim_api_engine::ios::*;
    pub(super) use std::path::Path;
    pub(super) use std::sync::Arc;
    pub(super) use std::sync::atomic::{AtomicU64, Ordering};
    pub(super) use std::thread::sleep;
    pub(super) use std::time::{Duration, Instant};
    pub(super) use base64::Engine as _;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_core::already::StoppedCleanup;
    pub(super) use sim_core::boot_watch::{self, Budget, Seen, Stage};
    pub(super) use sim_core::debug;
    pub(super) use sim_core::device::DeviceState;
    pub(super) use sim_core::device_stuck::BootStart;
    pub(super) use sim_core::duo;
    pub(super) use sim_core::form_factor::FormFactor;
    pub(super) use sim_core::geometry::{Point, Size};
    pub(super) use sim_core::gesture::{Sample, ScreenEdge, pace, pace_samples};
    pub(super) use sim_core::hid::{Button, KeyEvent};
    pub(super) use sim_core::indigo::PointerButton;
    pub(super) use sim_core::pointer::{self, Held, HeldPointer, Mover, PointerAction, Press};
    pub(super) use sim_core::reuse::{BootKey, Reuse};
    pub(super) use sim_core::rotation::{Epoch, Rotation};
    pub(super) use sim_core::screenshot::{Format, Shape};
    pub(super) use sim_core::scroll::WheelStopped;
    pub(super) use sim_core::shot::{Lookup, ShotCache};
    pub(super) use sim_core::stylus::PenPhase;
    pub(super) use sim_core::vision::{self, VisionCommand, VisionState};
    pub(super) use sim_core::worker::Workers;
    pub(super) use sim_coresim::{Appearance, Context, Device, Direction, Display, Hid, Orientation, StateWatch, WatchGesture};
    pub(super) use crate::ios_logs::{LogPipe, LogSource, LogStreams};
    pub(super) use crate::params::{
        PointerRequest, button, crown_delta, display, err, image_result, need_bool, need_str, opt_bool, opt_edge, opt_form_factor,
        opt_orientation, opt_u64, pairs, pencil_request, pointer_request, remote_swipe_samples, screenshot_result, scroll_params, shot_shape,
        str_param, strings, swipe_samples, tap_samples, touch_sample,
    };
    pub(super) use crate::pointer_mark::{self, PointerMark};
    pub(super) use crate::refuse_early::{
        Route, TypeRequest, ca_debug_request, carplay_edge, exec_request, gesture_screen, key_usage, no_stock_keys, open_url_route, opt_panel,
        select_request, type_request, vision_command,
    };
    pub(super) use crate::settle::options as settle_options;
    pub(super) use crate::settle::{Settled, put_load, round, rule as settle_rule};
    pub(super) use act::{act_node, global as global_action};
    #[cfg(any(test, feature = "testing"))]
    pub(super) use golden::options_text as golden_options_text;
    pub(super) use golden::{ClonePlan, clones_for_boot, discard_clones, registry_or_empty as golden_registry};
    pub(super) use park::{ensure_unparked, parked_states, sweep as sweep_parked};
    #[cfg(any(test, feature = "testing"))]
    pub(super) use park::{park_options, unpark_options};
    pub(super) use stock_tools::Via;
    pub(super) use text::act_text;
    pub(super) use crate::inspect::with_proxies;
    pub(super) use sim_prefs_links::{Opener, PerSet};
}
use of_source::*;

/// #5152: agents ask for all kinds of sizes, and each kept picture is memory: a screen keeps its
/// full-size PNG and the last picture of any other shape.
#[test]
fn a_screen_keeps_its_png_and_one_other_picture() {
    use sim_core::rotation::Rotation::{Deg0, Deg90};
    use sim_core::screenshot::Shape;
    let (png, half) = (Shape::default(), Shape::new(Some(0.5), None, Some("jpeg"), None).expect("half"));
    let small = Shape::new(None, Some(1024), None, None).expect("small");
    assert!(sim_api_engine::ios::replaces_shot(&(0, half, Deg0), &(0, small, Deg0)));
    assert!(sim_api_engine::ios::replaces_shot(&(0, png, Deg0), &(0, png, Deg90)), "another turn");
    assert!(!sim_api_engine::ios::replaces_shot(&(0, png, Deg0), &(0, half, Deg0)));
    assert!(!sim_api_engine::ios::replaces_shot(&(1, half, Deg0), &(0, half, Deg0)), "the other screen's");
}

#[test]
fn a_canceled_boot_stops_looking_at_its_device() {
    let looks = std::cell::Cell::new(0);
    let look = || {
        looks.set(looks.get() + 1);
        sim_core::boot_watch::Sample {
            state: "Booting".into(),
            booted: false,
            boot_finished: Some(false),
            display: false,
            surface: false,
        }
    };
    let budget = sim_api_engine::ios::Budget::new(std::time::Instant::now(), std::time::Duration::from_secs(600));
    let e = sim_api_engine::ios::wait_booted("U", &budget, look, &|| looks.get() == 2).expect_err("canceled");
    assert_eq!((e.as_str(), looks.get()), (crate::settle::CANCELED_BOOTING, 2));
}

#[test]
fn inspecting_a_simulator_refuses_androids_trust() {
    assert_eq!(refuse_trust(&json!({"on": true, "trust": null})), Ok(()));
    assert!(refuse_trust(&json!({"on": true, "trust": "manual"})).is_err_and(|e| e.contains("Android") && e.contains("omit")));
}

#[test]
fn shutting_down_a_device_that_is_off_runs_the_hinge_camera_and_vision_cleanups() {
    use sim_core::already::StoppedCleanup::{Camera, Hinge, Vision};
    // `already_off` itself: dropping a step from what it runs fails here.
    let mut seen = Vec::new();
    let answer = sim_api_engine::ios::already_off_with("U", &mut |step, udid| seen.push((step, udid.to_owned())));
    assert_eq!(answer, sim_core::already::answer());
    assert_eq!(seen, [(Hinge, "U".to_owned()), (Camera, "U".to_owned()), (Vision, "U".to_owned())]);
    // The stop that follows a real shutdown has ended the hinge already.
    let mut after = Vec::new();
    sim_api_engine::ios::run_stopped_cleanups("U", false, &mut |step, _| after.push(step));
    assert_eq!(after, [Camera, Vision]);
}

thread_local! {
    static RAN: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Effects that only say which of them ran, for which device.
fn recording() -> sim_api_engine::ios::CleanupEffects {
    fn ran(name: &str, udid: &str) {
        RAN.with(|r| r.borrow_mut().push(format!("{name} {udid}")));
    }
    sim_api_engine::ios::CleanupEffects { hinge: |u| ran("hinge", u), camera: |u| ran("camera", u), vision: |u| ran("vision", u) }
}

fn ran() -> Vec<String> {
    RAN.with(|r| std::mem::take(&mut *r.borrow_mut()))
}

/// Each step does its own cleanup and no other: an arm of `run_cleanup` that does nothing, or
/// another's work, fails here.
#[test]
fn each_stopped_cleanup_runs_its_own_effect_only() {
    use sim_core::already::StoppedCleanup::{Camera, Hinge, Vision};
    ran();
    for (step, name) in [(Hinge, "hinge"), (Camera, "camera"), (Vision, "vision")] {
        sim_api_engine::ios::run_cleanup_with(&recording(), step, "U");
        assert_eq!(ran(), [format!("{name} U")]);
    }
}

/// `already_off` and `after_stop` themselves, through `run_cleanup` and its arms: a closure that
/// skips the hinge or the camera, or an arm that does nothing, fails here.
#[test]
fn a_shutdown_runs_the_cleanups_of_its_case_end_to_end() {
    ran();
    sim_api_engine::ios::CLEANUP_EFFECTS_PIN.with(|p| p.set(Some(recording())));
    let answer = sim_api_engine::ios::already_off("U");
    let off = ran();
    sim_api_engine::ios::after_stop("U");
    let stopped = ran();
    sim_api_engine::ios::CLEANUP_EFFECTS_PIN.with(|p| p.set(None));
    assert_eq!(answer, sim_core::already::answer());
    assert_eq!(off, ["hinge U", "camera U", "vision U"], "a device that was off had nothing ended yet");
    assert_eq!(stopped, ["camera U", "vision U"], "a stop ended the hinge before it");
}

#[test]
fn shutting_down_a_device_that_is_off_still_forgets_what_it_kept() {
    let key = (None, "00000000-0000-0000-0000-4446".to_owned());
    let mut state = sim_core::vision::VisionState::default();
    state.pinch = Some(sim_core::geometry::Point::new(0.5, 0.5));
    sim_api_engine::ios::keep_vision(key.clone(), state);
    assert_eq!(sim_api_engine::ios::vision_state(&key), state);
    assert_eq!(sim_api_engine::ios::already_off(&key.1), sim_core::already::answer());
    assert_eq!(sim_api_engine::ios::vision_state(&key), sim_core::vision::VisionState::default(), "vision's state is forgotten");
}

#[test]
fn a_timed_start_launches_without_the_liveness_watch() {
    // The watch sleeps inside `launch`, before the first sample: it would be in every timed start.
    for restart in [true, false] {
        let p = sim_api_engine::ios::startup_launch_params(restart);
        assert_eq!(p["wait_alive_ms"], 0);
        assert_eq!(p["restart"], restart);
        assert_eq!(sim_core::launch::wait_alive_ms(&p), Ok(0));
    }
}

#[test]
fn logs_refuse_a_last_that_is_no_window() {
    use serde_json::json;
    assert_eq!(sim_api_engine::ios::log_options(&json!({"last": "5m"})).map(|o| o.0), Ok("5m"));
    assert_eq!(sim_api_engine::ios::log_options(&json!({})).map(|o| o.0), Ok("1m"));
    let e = sim_api_engine::ios::log_options(&json!({"last": "banana"})).expect_err("banana");
    assert!(e.contains("<n>s, <n>m, <n>h or <n>d"), "{e}");
}

#[test]
fn open_url_without_a_target_app_names_none_and_never_reads_or_waits() {
    // `route: auto` (or none) has no app to wait for: no app, no read, no pause (the front app
    // right after the open is the previous one, #3135), even if the clock never expires.
    let (mut reads, mut pauses) = (0, 0);
    let app = sim_api_engine::ios::settle_foreground(
        None,
        &mut || {
            reads += 1;
            Some("com.example.same".to_owned())
        },
        &mut || pauses += 1,
        &mut || false,
    );
    assert_eq!((app, reads, pauses), (None, 0, 0));
    // `route: app` polls until the app is in front.
    let mut seq = vec![Some("com.apple.springboard".to_owned()), Some("dev.x".to_owned())].into_iter();
    let mut pauses = 0;
    let app = sim_api_engine::ios::settle_foreground(Some("dev.x"), &mut || seq.next().flatten(), &mut || pauses += 1, &mut || false);
    assert_eq!((app.as_deref(), pauses), (Some("dev.x"), 1));
    // ...and gives up at the deadline, answering what it last saw.
    let app = sim_api_engine::ios::settle_foreground(Some("dev.x"), &mut || Some("other".to_owned()), &mut || {}, &mut || true);
    assert_eq!(app.as_deref(), Some("other"));
}

#[test]
fn simctl_resolution_takes_the_trimmed_path_and_keeps_the_missing_xcode_error() {
    let ok = sim_api_engine::ios::simctl_resolution(Some(0), "/X.app/Contents/Developer/usr/bin/simctl\n");
    assert_eq!(ok.as_deref(), Ok("/X.app/Contents/Developer/usr/bin/simctl"));
    for (code, out) in [(Some(1), ""), (None, "/x/simctl\n"), (Some(0), "  \n")] {
        let e = sim_api_engine::ios::simctl_resolution(code, out).expect_err("no simctl");
        assert!(e.contains("xcrun has no simctl") && e.contains("xcode-select -s"), "{e}");
    }
}

#[test]
fn a_helper_start_failure_for_the_runtime_lasts_and_any_other_is_retried_later() {
    // #2744: a runtime the helper isn't built for stays stock; a helper slow to listen on a
    // loaded host, or a device not booted yet, is left alone for a while, then asked again.
    assert!(sim_api_engine::ios::start_failure_lasts("unsupported: iOS 15.0 has no simulator SDK"));
    assert!(sim_api_engine::ios::start_failure_lasts("not_built: the accessibility helper can't be built: clang"));
    assert!(!sim_api_engine::ios::start_failure_lasts("extract: accessibility helper: the helper wasn't listening in 10s"));
    assert!(!sim_api_engine::ios::start_failure_lasts("not_booted: iPhone 17 isn't booted; boot it first"));
    assert!(!sim_api_engine::ios::retries_helper(true, std::time::Duration::from_secs(86_400)));
    assert!(!sim_api_engine::ios::retries_helper(false, std::time::Duration::from_secs(10)));
    assert!(!sim_api_engine::ios::retries_helper(false, sim_api_engine::ios::DEFAULTS_HELPER_RETRY_AFTER - std::time::Duration::from_secs(1)));
    assert!(sim_api_engine::ios::retries_helper(false, sim_api_engine::ios::DEFAULTS_HELPER_RETRY_AFTER));
    // The helper's budget leaves the stock tool most of a locale call's 10 s.
    assert!(sim_api_engine::ios::DEFAULTS_HELPER_WITHIN + sim_api_engine::ios::DEFAULTS_STOCK_AT_LEAST <= std::time::Duration::from_secs(10));
}

/// `foreground`'s native path (#2627): one failed read nulls its own fields and the call
/// answers; only both failing fails it (so `auto` can fall back to stock).
#[test]
fn foreground_one_failed_read_nulls_its_fields() {
    use sim_a11y::ios_ax::{Observation, Window, WindowKind};
    use sim_a11y::{A11yNode, Role};
    let app = Window {
        pid: 812,
        bundle_id: Some("com.apple.Preferences".into()),
        kind: WindowKind::Application,
        class: None,
        bounds: None,
        focused: false,
        root: A11yNode::new(Role::Other),
    };
    let o = || Observation {
        windows: vec![app.clone()],
        focus: None,
        errors: vec![],
        enabled_app_accessibility: false,
        automation: None,
        voiceover: None,
        helper_ms: 0.0,
        turn: None,
        card_hits: vec![],
        scale: None,
    };
    let failed = || Err::<Observation, String>("the helper didn't start".into());
    let f = sim_api_engine::ios::foreground_native_answer(Ok(0), Some(0), "portrait", Some(FormFactor::Phone), Ok(o())).expect("both read");
    assert_eq!(
        (f["bundle_id"].as_str(), f["pid"].as_i64(), f["locked"].as_bool()),
        (Some("com.apple.Preferences"), Some(812), Some(false))
    );
    // The apps failed: their fields are null, the lock state stands.
    let f = sim_api_engine::ios::foreground_native_answer(Ok(1), Some(0), "portrait", Some(FormFactor::Phone), failed()).expect("lock state read");
    assert!(f["bundle_id"].is_null() && f["pid"].is_null() && f["app_switcher"].is_null(), "{f}");
    assert_eq!(
        (f["keyguard_showing"].as_bool(), f["locked"].as_bool(), f["screen_on"].as_bool()),
        (Some(true), Some(true), Some(true))
    );
    // The lock state failed: locked and keyguard_showing are null, the front app stands.
    let f =
        sim_api_engine::ios::foreground_native_answer(Err("notify".into()), None, "portrait", Some(FormFactor::Phone), Ok(o())).expect("apps read");
    assert!(f["locked"].is_null() && f["keyguard_showing"].is_null() && f["screen_on"].is_null(), "{f}");
    assert_eq!((f["bundle_id"].as_str(), f["orientation"].as_str()), (Some("com.apple.Preferences"), Some("portrait")));
    // Both failed: the call fails, naming both.
    let e = sim_api_engine::ios::foreground_native_answer(Err("notify".into()), None, "portrait", Some(FormFactor::Phone), failed())
        .expect_err("both failed");
    assert!(e.contains("lock state: notify") && e.contains("didn't start"), "{e}");
}

use std::time::Duration;

#[test]
fn type_reports_what_a_restore_could_not_put_back() {
    use sim_core::pasteboard::Restore;
    let settle = Duration::from_millis(500);
    let whole = sim_api_engine::ios::restore_report(&Restore::default(), settle);
    assert_eq!(whole["clipboard_restored"], true);
    assert!(whole.get("not_restored").is_none() && whole.get("reason").is_none());
    let mixed = sim_api_engine::ios::restore_report(&Restore { lost: vec!["public.png".into()], reason: None }, settle);
    assert_eq!(mixed["not_restored"], serde_json::json!(["public.png"]));
    let failed = sim_api_engine::ios::restore_report(&Restore { lost: vec![], reason: Some("simctl pbinfo: boom".into()) }, settle);
    assert_eq!(failed["not_restored"], serde_json::json!(["unknown"]));
    assert_eq!(failed["reason"], "simctl pbinfo: boom");
    assert_eq!(failed["clipboard_restored"], true);
}

/// The head turned in one worker is still the head when the idle worker is let go and made
/// again in the same boot (its count of state changes starts over), and a new boot recenters.
#[test]
fn vision_keeps_the_head_for_a_worker_made_again_in_the_same_boot() {
    use sim_core::vision::VisionCommand;
    let screen = sim_core::geometry::Size::new(3840.0, 2160.0);
    let boot = sim_api_engine::ios::vision_boot(true, Some(1000.5));
    let key = (None, "vision-same-boot".to_owned());
    let (_, turned) =
        sim_api_engine::ios::vision_state(&key).in_boot(boot).plan(VisionCommand::Look { yaw: 60.0, pitch: 0.0 }, screen, false).expect("look");
    sim_api_engine::ios::keep_vision(key.clone(), turned);
    // A new worker reads the same boot from when it began, not from its own counter.
    let again = sim_api_engine::ios::vision_state(&key).in_boot(sim_api_engine::ios::vision_boot(true, Some(1000.5)));
    assert_eq!(again.head.yaw, 60.0, "the head survives a worker made again");
    let (_, next) = again.plan(VisionCommand::Look { yaw: 10.0, pitch: 0.0 }, screen, false).expect("look");
    assert_eq!(next.head.yaw, 70.0, "turns compose onto the kept head");
    let rebooted = sim_api_engine::ios::vision_state(&key).in_boot(sim_api_engine::ios::vision_boot(true, Some(2000.0)));
    assert_eq!(rebooted.head.yaw, 0.0, "a new boot starts recentered");
    assert_eq!(sim_api_engine::ios::vision_boot(false, Some(1000.5)), None, "not booted: no boot to keep");
}

/// A device that shuts down or is deleted takes its `vision` state with it, in every set, and
/// leaves other devices' alone.
#[test]
fn forgetting_a_device_drops_only_its_vision_state() {
    use sim_core::vision::VisionState;
    let gone = |set: Option<&str>| (set.map(str::to_owned), "vision-forget-gone".to_owned());
    let other = (None, "vision-forget-other".to_owned());
    let mut turned = VisionState::default();
    turned.head.yaw = 30.0;
    for key in [gone(None), gone(Some("/set")), other.clone()] {
        sim_api_engine::ios::keep_vision(key, turned);
    }
    sim_api_engine::ios::forget_vision("vision-forget-gone");
    assert_eq!(sim_api_engine::ios::vision_state(&gone(None)).head.yaw, 0.0);
    assert_eq!(sim_api_engine::ios::vision_state(&gone(Some("/set"))).head.yaw, 0.0);
    assert_eq!(sim_api_engine::ios::vision_state(&other).head.yaw, 30.0);
}

/// `carplay on` refuses an iPad before it builds or injects the shim its iOS 27 runtime would
/// need (#1084); `off` still takes a shim out on any iOS 27 device.
#[test]
fn carplay_on_an_ipad_is_refused_before_the_shim() {
    use sim_core::device::{DeviceInfo, DeviceState};
    use sim_core::form_factor::FormFactor;
    use sim_core::platform::{AppleOs, Platform, SubPlatform};
    let device = |form_factor, os, runtime: &str| DeviceInfo {
        udid: "U".into(),
        name: "d".into(),
        state: DeviceState::Booted,
        runtime_id: format!("com.apple.CoreSimulator.SimRuntime.{runtime}"),
        device_type_id: String::new(),
        available: true,
        platform: Platform::Ios,
        form_factor: Some(form_factor),
        sub_platform: Some(SubPlatform::Apple(os)),
        runner: None,
        physical: false,
    };
    let ipad = device(FormFactor::Tablet, AppleOs::IpadOs, "iOS-27-2");
    let e = sim_api_engine::ios::carplay_needs_shim(&ipad, true).expect_err("an iPad");
    assert!(e.contains("CarPlay attaches to an iPhone"), "{e}");
    assert_eq!(sim_api_engine::ios::carplay_needs_shim(&ipad, false), Ok(true));
    let iphone = |runtime| device(FormFactor::Phone, AppleOs::Ios, runtime);
    assert_eq!(sim_api_engine::ios::carplay_needs_shim(&iphone("iOS-27-2"), true), Ok(true));
    assert_eq!(sim_api_engine::ios::carplay_needs_shim(&iphone("iOS-26-5"), true), Ok(false));
}

#[test]
fn a_bare_rotate_turns_from_the_devices_own_orientation_not_the_cache() {
    use sim_api_engine::ios::Orientation as O;
    // Turned elsewhere since simee's last turn: the read wins.
    assert_eq!(sim_api_engine::ios::next_step(Some(O::LandscapeRight), Some(O::Portrait)), O::LandscapeRight.clockwise());
    // The read is unavailable: the cache, then portrait.
    assert_eq!(sim_api_engine::ios::next_step(None, Some(O::LandscapeLeft)), O::LandscapeLeft.clockwise());
    assert_eq!(sim_api_engine::ios::next_step(None, None), O::Portrait.clockwise());
}

#[test]
fn two_rotates_of_one_device_take_turns_and_other_devices_don_t_wait() {
    let (a, b) = (sim_api_engine::ios::turn_lock("duo-a"), sim_api_engine::ios::turn_lock("duo-a"));
    assert!(std::sync::Arc::ptr_eq(&a, &b), "one lock per device");
    let held = a.lock().expect("lock");
    assert!(b.try_lock().is_err(), "a second bare rotate waits for the first, then turns from its result");
    assert!(sim_api_engine::ios::turn_lock("duo-b").try_lock().is_ok(), "another device turns meanwhile");
    drop(held);
    assert!(b.try_lock().is_ok());
}

#[test]
fn keys_go_a_gap_apart_and_twenty_characters_type_in_under_a_fifth_of_a_second() {
    let gap = Duration::from_millis(3);
    assert_eq!(sim_api_engine::ios::key_delays(2, gap), [Duration::ZERO, gap, gap], "down at once, up a gap later, then a gap");
    assert_eq!(sim_api_engine::ios::key_delays(0, gap), [Duration::ZERO]);
    let typed =
        |text: &str| sim_api_engine::ios::key_delays(sim_core::hid::key_events(text).expect("keys").len(), sim_api_engine::ios::KEY_GAP).iter().sum::<Duration>();
    assert!(typed("abcdefghijklmnopqrst") <= Duration::from_millis(200), "{:?}", typed("abcdefghijklmnopqrst"));
    // Before: 30 ms a key, 20 more with shift; the same plan at 15 ms a report would be 600 ms.
    assert!(typed("Hello, World! Ok 42?") <= Duration::from_millis(200), "{:?}", typed("Hello, World! Ok 42?"));
}

#[test]
fn only_home_and_lock_hold_the_measured_default_and_only_on_an_iphone_or_ipad() {
    use sim_core::form_factor::FormFactor;
    use sim_core::hid::Button;
    for f in [FormFactor::Phone, FormFactor::Tablet, FormFactor::Foldable] {
        for b in [Button::Home, Button::Lock] {
            assert_eq!(sim_api_engine::ios::button_hold(b, Some(f)), sim_api_engine::ios::BUTTON_HOLD, "{b:?} on {f:?}");
        }
        for b in [Button::Side, Button::Siri, Button::ApplePay, Button::Action, Button::VolumeUp] {
            assert_eq!(sim_api_engine::ios::button_hold(b, Some(f)), Duration::from_millis(80), "{b:?} on {f:?}: unmeasured, as before");
        }
    }
    for f in [Some(FormFactor::Tv), Some(FormFactor::Watch), Some(FormFactor::Vision), None] {
        assert_eq!(sim_api_engine::ios::button_hold(Button::Home, f), Duration::from_millis(80), "{f:?}: unmeasured, as before");
    }
    assert!(sim_api_engine::ios::BUTTON_HOLD <= Duration::from_millis(20));
}

/// A launch or a link right after a home press waits for what is left of the settle, once (#4978).
#[test]
fn a_launch_waits_out_a_home_press_and_nothing_else() {
    let now = std::time::Instant::now();
    let ago = |ms| now.checked_sub(Duration::from_millis(ms));
    assert_eq!(sim_api_engine::ios::home_settle_left(None, now), Duration::ZERO, "no press");
    assert_eq!(sim_api_engine::ios::home_settle_left(Some(now), now), sim_api_engine::ios::HOME_SETTLE);
    assert_eq!(sim_api_engine::ios::home_settle_left(ago(100), now), sim_api_engine::ios::HOME_SETTLE - Duration::from_millis(100));
    assert_eq!(sim_api_engine::ios::home_settle_left(ago(3000), now), Duration::ZERO, "long done");
    let udid = "a-launch-waits-out-a-home-press";
    sim_api_engine::ios::HOME_PRESSES.lock().expect("presses").insert(udid.to_owned(), now);
    sim_api_engine::ios::settle_home_press(udid);
    assert!(now.elapsed() >= sim_api_engine::ios::HOME_SETTLE);
    let again = Instant::now();
    sim_api_engine::ios::settle_home_press(udid);
    assert!(again.elapsed() < sim_api_engine::ios::HOME_SETTLE, "waited for once");
}

/// A touch right after a turn waits for what is left of it; keys, buttons and a drag under way don't.
#[test]
fn a_touch_waits_out_a_turn_and_nothing_else_does() {
    let now = std::time::Instant::now();
    let ago = |ms| now.checked_sub(Duration::from_millis(ms));
    assert_eq!(sim_api_engine::ios::turn_settle_left(None, now), Duration::ZERO, "no turn");
    assert_eq!(sim_api_engine::ios::turn_settle_left(Some(now), now), sim_api_engine::ios::TURN_SETTLE);
    assert_eq!(sim_api_engine::ios::turn_settle_left(ago(300), now), sim_api_engine::ios::TURN_SETTLE - Duration::from_millis(300));
    assert_eq!(sim_api_engine::ios::turn_settle_left(ago(5000), now), Duration::ZERO, "long done");
    let udid = "a-touch-waits-out-a-turn";
    sim_api_engine::ios::TURNED.lock().expect("turns").insert(udid.to_owned(), now);
    sim_api_engine::ios::settle_turn(udid);
    assert!(now.elapsed() >= sim_api_engine::ios::TURN_SETTLE);

    let down = |method: &str, p: Value| sim_api_engine::ios::puts_fingers_down(method, &p);
    let waits: Vec<&str> = sim_api_engine::ios::INPUT_METHODS.iter().copied().filter(|m| down(m, json!({}))).collect();
    assert_eq!(waits, ["tap", "swipe", "scroll", "pinch", "multi_touch", "drag_path", "drag_and_drop"]);
    assert!(down("touch", json!({"phase": "down"})));
    assert!(!down("touch", json!({"phase": "move"})) && !down("touch", json!({"phase": "up"})));
}

/// A `UISwitch` ignores a touch that begins and ends within one display frame.
#[test]
fn a_tap_holds_for_two_display_frames() {
    let frame = Duration::from_secs(1) / 60;
    assert!(sim_api_engine::ios::TAP_HOLD >= 2 * frame && sim_api_engine::ios::TAP_HOLD < 3 * frame, "{:?}", sim_api_engine::ios::TAP_HOLD);
}

/// Only a short press of the side button locks, so only that waits for the lock to show (#4853).
#[test]
fn a_short_press_of_the_lock_button_locks() {
    let ms = |ms| Some(Duration::from_millis(ms));
    assert!(sim_api_engine::ios::locks_screen(Button::Lock, None) && sim_api_engine::ios::locks_screen(Button::Side, ms(10)));
    assert!(!sim_api_engine::ios::locks_screen(Button::Lock, ms(2000)), "the power-off slider");
    assert!(!sim_api_engine::ios::locks_screen(Button::Home, None));
}

/// `screen`, `tap`, `swipe`, `touch` and `stylus` take the upright screen's pixels, the
/// screenshot's (#943): a point seen in a turned device's screenshot lands on the panel pixel
/// that shows it, an edge on the panel edge shown there; `panel: true` keeps the framebuffer's
/// own pixels (the desktop and the display stream).
#[test]
fn touches_take_the_upright_screens_pixels_as_its_screenshot_shows_them() {
    use sim_core::geometry::{Point, Size};
    use sim_core::gesture::ScreenEdge;
    use sim_core::hid::Orientation;
    use sim_core::rotation::{Rotation, ios_upright};
    let iphone = "com.apple.CoreSimulator.SimDeviceType.iPhone-17";
    let raw = (1206, 2622);
    let phone = Some(FormFactor::Phone);
    // Each orientation: the upright size, and where the screenshot's top-left area lands on the
    // panel (normalized), as the frames' turn draws it (the interface's top-left corner).
    let cases = [
        (Orientation::Portrait, (1206.0, 2622.0), (0.0, 0.0)),
        (Orientation::LandscapeRight, (2622.0, 1206.0), (0.0, 1.0)),
        (Orientation::LandscapeLeft, (2622.0, 1206.0), (1.0, 0.0)),
        (Orientation::PortraitUpsideDown, (1206.0, 2622.0), (1.0, 1.0)),
    ];
    for (o, size, corner) in cases {
        let turn = ios_upright(iphone, phone, raw, Some(o), || o);
        let screen = sim_api_engine::ios::Touched { raw, ui: None, id: None, turn, scale: None };
        assert_eq!(screen.size(), Size::new(size.0, size.1), "{o:?}");
        assert_eq!(screen.on_panel(Point::new(0.0, 0.0), None).0, Point::new(corner.0, corner.1), "{o:?}");
        // The panel's own pixels, whatever the orientation.
        let panel = screen.facing(true);
        assert_eq!(panel.size(), Size::new(1206.0, 2622.0), "{o:?} panel");
        assert_eq!(
            panel.on_panel(Point::new(603.0, 1311.0), Some(ScreenEdge::Bottom)),
            (Point::new(0.5, 0.5), Some(ScreenEdge::Bottom))
        );
    }
    // Settings' search field in a landscape-right screenshot (2622x1206), near its top-left:
    // on the panel it is near the left edge, low down.
    let landscape = sim_api_engine::ios::Touched { raw, ui: None, id: None, turn: Rotation::Deg90, scale: None };
    let (at, edge) = landscape.on_panel(Point::new(262.2, 120.6), Some(ScreenEdge::Bottom));
    assert!((at.x - 0.1).abs() < 1e-9 && (at.y - 0.9).abs() < 1e-9, "{at:?}");
    assert_eq!(edge, Some(ScreenEdge::Right), "the upright bottom (home) edge is the panel's right");
    // An iPhone Duo's inner screen is turned even in portrait: the upright screen is 2853x2007.
    let duo = "com.apple.CoreSimulator.SimDeviceType.iPhone-Duo";
    let inner = sim_core::duo::INNER_PX;
    let turn = ios_upright(duo, Some(FormFactor::Foldable), inner, None, || Orientation::Portrait);
    let screen = sim_api_engine::ios::Touched { raw: inner, ui: None, id: Some(2), turn, scale: None };
    assert_eq!(screen.size(), Size::new(2853.0, 2007.0));
    assert_eq!(screen.on_panel(Point::new(0.0, 2007.0), Some(ScreenEdge::Bottom)), (Point::new(1.0, 1.0), Some(ScreenEdge::Right)));
}

#[test]
fn a_second_built_in_screen_is_an_inner_screen_only_on_the_duo() {
    let duo = "com.apple.CoreSimulator.SimDeviceType.iPhone-Duo";
    assert_eq!(sim_api_engine::ios::inner_for(duo, Some(3)), Some(3));
    assert_eq!(sim_api_engine::ios::inner_for(duo, None::<u32>), None);
    assert_eq!(sim_api_engine::ios::inner_for("com.apple.CoreSimulator.SimDeviceType.iPad-Pro", Some(3)), None);
    assert_eq!(sim_api_engine::ios::inner_for("", Some(3)), None);
}


/// A pasteboard holding text in memory; `garble` changes what a set stores, as a wrong locale does.
struct Board {
    text: std::cell::RefCell<String>,
    garble: bool,
}

impl paste::Pasteboard for Board {
    fn get(&self) -> Result<String, String> {
        Ok(self.text.borrow().clone())
    }
    fn set(&self, text: &str) -> Result<(), String> {
        *self.text.borrow_mut() = if self.garble { text.replace('\u{e9}', "\u{c3}\u{a9}") } else { text.to_owned() };
        Ok(())
    }
    fn lost(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
}

#[test]
fn a_camera_feed_finds_its_simulator_in_the_set_its_data_is_in() {
    let home = Path::new("/Users/me");
    let data = |set: &str| Path::new(set).join("0A0B/data");
    assert_eq!(camera_set(&data("/Users/me/Library/Developer/CoreSimulator/Devices"), Some(home)), None);
    assert_eq!(camera_set(&data("/farm/sims"), Some(home)).as_deref(), Some("/farm/sims"));
    assert_eq!(camera_set(Path::new("/"), Some(home)), None);
}

#[test]
fn the_clipboard_round_trips_unicode_and_a_garbled_set_is_an_error() {
    let board = Board { text: Default::default(), garble: false };
    let text = "\u{e9}t\u{e9} \u{65e5}\u{672c}\u{8a9e} \u{1f44b}\u{1f3fd}\ntwo  spaces";
    assert_eq!(clipboard_set(&board, text), Ok(Value::Null));
    assert_eq!(clipboard_get(&board), Ok(json!({ "text": text })));
    // Types that can't be listed don't cost the text; those that can are named (#5321).
    struct Other(Result<Vec<String>, String>);
    impl paste::Pasteboard for Other {
        fn get(&self) -> Result<String, String> {
            Ok("a".into())
        }
        fn set(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn lost(&self) -> Result<Vec<String>, String> {
            self.0.clone()
        }
    }
    assert_eq!(clipboard_get(&Other(Ok(vec!["public.png".into()]))), Ok(json!({ "text": "a", "types": ["public.png"] })));
    assert_eq!(clipboard_get(&Other(Err("simctl pbinfo: gone".into()))), Ok(json!({ "text": "a" })));
    let garbled = Board { text: Default::default(), garble: true };
    assert!(clipboard_set(&garbled, "\u{e9}t\u{e9}").expect_err("garbled").contains("after setting it to"));
}

/// A fake simulator service: it records the device set each connection asks for and refuses
/// it, so every method stops at its first connection and nothing reaches the real service.
fn fake_service() -> (Opener, Arc<std::sync::Mutex<Vec<Option<String>>>>) {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let record = seen.clone();
    let open: Opener = Arc::new(move |set: Option<&str>| {
        record.lock().expect("seen").push(set.map(str::to_owned));
        Err("the fake simulator service refuses every connection".to_owned())
    });
    (open, seen)
}

/// Every iOS method on a session whose service is [`fake_service`]: the sets each one opened.
fn opened_by_every_method(p: &Value, env: Option<&str>) -> Vec<(&'static str, Vec<Option<String>>, String)> {
    let mut opened = Vec::new();
    for (method, ..) in crate::METHODS {
        if !crate::platforms(method).contains(&sim_core::platform::Platform::Ios) {
            continue;
        }
        let (open, seen) = fake_service();
        let mut s = crate::session::Session {
            ios: Session::with_opener(open),
            fake_env_set: Some(env.map(str::to_owned)),
            ..Default::default()
        };
        let mut p = p.clone();
        // Where a name means something else to one method.
        match *method {
            "stylus" => p["button"] = json!(false),
            // iOS `type` takes `mode` auto only (#2435); the shared `mode` is another method's.
            "type" => p["mode"] = json!("auto"),
            "pointer" => {
                p["action"] = json!("move");
                p["button"] = json!("primary");
                p.as_object_mut().map(|o| (o.remove("to_x"), o.remove("to_y")));
            }
            // In pixels, or toward an element (#4767): this sweep gives pixels.
            "swipe" | "scroll" => drop(p.as_object_mut().map(|o| o.remove("direction"))),
            "contrast_check" => p["appearance"] = json!("both"),
            "watch_gesture" => p["gesture"] = json!("double-tap"),
            "privacy" => p["action"] = json!("grant"),
            "vision" => p["action"] = json!("recenter"),
            // A link joins two devices; `links`' state is a link state's name.
            "link" => p["devices"] = json!(["409409A0-0000-4000-8000-000000000409", "409409A0-0000-4000-8000-000000000410"]),
            "links" => p["state"] = json!("active"),
            "app_links" => p["state"] = json!("verified"),
            "notifications" => p["source"] = json!("store"),
            "signposts" => p["category"] = json!("a"),
            "a11y_audit" => p["level"] = json!("aa"),
            "act" => p["args"] = json!({}),
            // `observe`'s scope is an element (#4919); the shared one is `audio_route`'s direction.
            "observe" => drop(p.as_object_mut().map(|o| o.remove("scope"))),
            "audio_route" => p["uid"] = json!("default"),
            "clear_container" => drop(p.as_object_mut().map(|o| o.remove("bundle_id"))),
            // An app's lifecycle (#2442): a state's name and a crash signal's.
            "wait_for" => {
                p["for"] = json!("stable");
                p.as_object_mut().map(|o| (o.remove("text"), o.remove("selector")));
            }
            "notification" => {
                p["action"] = json!("find");
                p.as_object_mut().map(|o| (o.remove("key"), o.remove("button"), o.remove("reply")));
            }
            "navigate_to" => p["screen"] = json!("Home"),
            "nav_graph" => p["action"] = json!("read"),
            "keychain_items" => p["action"] = json!("list"),
            "explore" => p["mode"] = json!("hybrid"),
            // It names a target or lists them all: this sweep lists.
            "share_sheet" => {
                p["action"] = json!("list");
                p.as_object_mut().map(|o| (o.remove("label"), o.remove("bundle_id")));
            }
            "set_ui_state" => {
                p["fields"] = json!([{"selector": {"text": "Name"}, "value": "Ada"}]);
                p["direction"] = json!("down");
            }
            "wait_for_app_state" => p["state"] = json!("running"),
            "crash_app" => p["signal"] = json!("SIGABRT"),
            // Names its app as `app` (`a11y_tree`'s `app` instead picks a window, so every_param has none).
            "ui_updates" => p["app"] = json!("dev.simee.none"),
            // A bundle's manifest says whose it is; with none to read, `platform` does.
            "import" => p["platform"] = json!("ios"),
            // The host's tools: a platform they refuse stops them before they scan this host.
            "tooling_inventory" | "tooling_check" | "tooling_stage" | "tooling_apply" | "tooling_cleanup" | "tooling_setup_plan"
            | "tooling_setup" | "tooling_xcode" | "tooling_pin" | "storage" | "reclaim" | "storage_mark" => {
                p["platform"] = json!("none");
            }
            _ => {}
        }
        takes_only(method, &mut p);
        let result = crate::table::call(&mut s, method, &p);
        let seen = seen.lock().expect("seen").clone();
        opened.push((*method, seen, result.err().unwrap_or_default()));
    }
    opened
}

// Which methods connect to the service: lists every host checks (`ios_service.rs`, #1612).
use crate::ios_service::{NO_SERVICE, WHEN_SIMULATORS_RUN};

/// Keeps the keys of `p` that `method` takes, by the dispatcher's own check (`check_known`, #4204):
/// it refuses any other before the call reaches its device, so each call carries its own keys.
fn takes_only(method: &str, p: &mut Value) {
    if let Some(given) = p.as_object_mut() {
        given.retain(|key, value| crate::schema::check_known(method, &json!({ key.as_str(): value.clone() })).is_ok());
    }
}

/// The parameters every method needs to get as far as its device: a UDID nothing has, so even a
/// method that reached the real service would find no device.
fn every_param(set: Option<&str>) -> Value {
    const UDID: &str = "409409A0-0000-4000-8000-000000000409";
    let strings: &[(&str, &str)] = &[
        ("device", UDID),
        ("name", "simee-409"),
        ("device_type", "iPhone 17"),
        ("runtime", "iOS-27-2"),
        ("url", "https://example.com"),
        ("phrase", "what time is it"),
        ("path", "/nonexistent/simee-409"),
        ("bundle_id", "dev.simee.none"),
        ("text", "a"),
        ("key", "a"),
        ("button", "home"),
        ("whip_url", "http://127.0.0.1:9/whip"),
        ("store", "dev.simee.none"),
        ("program", "/usr/bin/true"),
        ("service", "photos"),
        ("orientation", "portrait"),
        ("direction", "up"),
        ("appearance", "light"),
        ("mode", "light"),
        ("language", "en"),
        ("domain", "dev.simee.none"),
        ("gesture", "swipe"),
        ("phase", "down"),
        ("action", "click"),
        ("facing", "back"),
        ("source", "test"),
        ("preset", "wifi"),
        ("inject", "launch"),
        ("capture_id", "c"),
        ("uid", "u"),
        ("admission", "ignore"),
        ("property", "p"),
        ("pattern", "p"),
        ("predicate", "1"),
        ("last", "1s"),
        ("command", "true"),
        ("type", "string"),
        ("scope", "output"),
        ("address", "0x1"),
        ("size", "large"),
        ("label", "mark"),
    ];
    let numbers: &[(&str, i64)] = &[
        ("x", 1),
        ("x1", 1),
        ("y1", 1),
        ("x2", 2),
        ("y2", 2),
        ("usage", 4),
        ("y", 1),
        ("to_x", 2),
        ("to_y", 2),
        ("level", 1),
        ("latitude", 1),
        ("longitude", 1),
        ("timeout_s", 1),
        ("wait_ms", 0),
        ("pid", 1),
        ("signal", 0),
        ("category", 1),
        ("option", 1),
        ("duration_ms", 1),
        ("ticks", 1),
        ("delta", 1),
        ("latency_ms", 0),
        ("value", 1),
        ("state", 1),
        ("scale", 1),
        ("angle", 0),
        ("dx", 0),
        ("dy", 1),
    ];
    let flags: &[(&str, bool)] = &[("on", true), ("settle", false), ("granted", true), ("suppressed", true), ("folded", true)];
    let mut p = serde_json::Map::new();
    p.extend(strings.iter().map(|(k, v)| ((*k).to_owned(), json!(v))));
    p.extend(numbers.iter().map(|(k, v)| ((*k).to_owned(), json!(v))));
    p.extend(flags.iter().map(|(k, v)| ((*k).to_owned(), json!(v))));
    p.insert("devices".into(), json!([UDID]));
    p.insert("region".into(), json!({"x": 0, "y": 0, "width": 1, "height": 1}));
    for empty in ["payload", "env"] {
        p.insert(empty.into(), json!({}));
    }
    for empty in ["ops", "commands", "args"] {
        p.insert(empty.into(), json!([]));
    }
    let mut p = Value::Object(p);
    if let Some(set) = set {
        p["set"] = json!(set);
    }
    p
}

/// #409: every iOS method connects on the device set the call names (`set`, over the
/// environment's), never on the default set, whatever thread it connects on (the session's,
/// a device's input worker, a boot thread).
#[test]
fn every_ios_method_connects_on_the_set_the_call_names() {
    // A set that is there: before that, `devices` asks no service and `runtimes` the default set (#6025).
    // Resolved up front: set names are resolved (`/tmp` is `/private/tmp` on macOS), so the
    // expected name must already be the resolved one.
    let scratch = sim_core::scratch::Scratch::new("simee-409");
    let root = std::fs::canonicalize(&scratch).expect("the scratch directory");
    let set_path = root.join("set");
    std::fs::create_dir_all(&set_path).expect("the set");
    let set = set_path.to_str().expect("utf-8").to_owned();
    let set = set.as_str();
    let mut quiet = Vec::new();
    for env in [None, Some("/nonexistent/simee-409/env-set")] {
        for (method, seen, why) in opened_by_every_method(&every_param(Some(set)), env) {
            assert!(seen.iter().all(|s| s.as_deref() == Some(set)), "`{method}` (environment {env:?}) connected on {seen:?}");
            if seen.is_empty() && env.is_none() && !WHEN_SIMULATORS_RUN.contains(&method) {
                quiet.push((method, why));
            }
        }
    }
    let names: Vec<&str> = quiet.iter().map(|(m, _)| *m).collect();
    std::fs::remove_dir_all(&root).ok();
    assert_eq!(
        names, NO_SERVICE,
        "these methods connected to no service; is one missing its device set? (Else add it to `ios_service.rs`' NO_SERVICE, in METHODS' order.) {quiet:#?}"
    );
}

/// #409: with no `set`, a method connects on the environment's set, and with neither on the
/// default set, exactly as before device sets.
#[test]
fn without_a_set_param_methods_connect_on_the_environment_set_else_the_default() {
    let scratch = sim_core::scratch::Scratch::new("simee-409-env");
    let env = std::fs::canonicalize(&scratch).expect("the scratch directory").display().to_string();
    let env = env.as_str();
    for (method, seen, _) in opened_by_every_method(&every_param(None), Some(env)) {
        assert!(seen.iter().all(|s| s.as_deref() == Some(env)), "`{method}` connected on {seen:?}, not the environment's set");
    }
    for (method, seen, _) in opened_by_every_method(&every_param(None), None) {
        assert!(seen.iter().all(Option::is_none), "`{method}` connected on {seen:?}, not the default set");
        if !WHEN_SIMULATORS_RUN.contains(&method) {
            assert_eq!(seen.is_empty(), NO_SERVICE.contains(&method), "`{method}` connected {seen:?}");
        }
    }
    // An empty `set` is the default set, whatever the environment says.
    for (method, seen, _) in opened_by_every_method(&every_param(Some("")), Some(env)) {
        assert!(seen.iter().all(Option::is_none), "`{method}` connected on {seen:?}, not the default set");
    }
}

/// The mutating and read iOS methods `backend::DECLARED` lists, driven through the dispatcher on a
/// fake service (no device, no host service): each reaches its iOS handler, which opens the device
/// set the call named, and a refusal comes back as that method's error, not another path's. A
/// `backend` the method can't take is refused before the service is opened.
#[test]
fn declared_ios_methods_dispatch_to_their_handlers_on_a_fake_service() {
    const UDID: &str = "409409A0-0000-4000-8000-000000000409";
    // Absolute and already resolved: the call names a set by its real path (`/tmp` is `/private/tmp`).
    const SET: &str = "/private/tmp/simee-2544-set";
    let dispatch = |method: &str, extra: Value| {
        let (open, seen) = fake_service();
        let mut s = crate::session::Session { ios: Session::with_opener(open), fake_env_set: Some(None), ..Default::default() };
        let mut p = json!({"set": SET, "device": UDID, "bundle_id": "com.example.app", "platform": "ios"});
        p.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
        takes_only(method, &mut p);
        let result = crate::table::call(&mut s, method, &p);
        let seen = seen.lock().expect("seen").clone();
        (result, seen)
    };
    let ios: Vec<&str> = crate::backend::rows()
        .filter(|(m, platform, _, _)| *platform == sim_core::platform::Platform::Ios && crate::backend::mutating(m))
        .map(|(m, ..)| m)
        .collect();
    for method in ["wake_and_unlock", "foreground", "app_info"] {
        assert!(ios.contains(&method) || !crate::backend::mutating(method), "{method} is declared on iOS");
        let (result, seen) = dispatch(method, json!({}));
        let err = result.expect_err(method);
        assert!(!seen.is_empty() && seen.iter().all(|s| s.as_deref() == Some(SET)), "{method} opened {seen:?}, not the set asked for");
        assert!(err.contains("the fake simulator service refuses"), "{method}: {err}");
    }
    // Native only: a `stock` request is refused by the plan, naming the method and platform, and nothing connects.
    let (result, seen) = dispatch("wake_and_unlock", json!({"backend": "stock"}));
    let err = result.expect_err("no stock path");
    assert!(err.contains("wake_and_unlock on ios"), "{err}");
    assert!(seen.is_empty(), "opened {seen:?}");
    // A value that isn't a backend is refused before any handler runs.
    for method in ["wake_and_unlock", "foreground", "app_info"] {
        let (result, seen) = dispatch(method, json!({"backend": "adb"}));
        assert!(result.expect_err(method).contains("auto|native|stock"), "{method}");
        assert!(seen.is_empty(), "{method} opened {seen:?}");
    }
    // Stock reads a device through the same service: its refusal is the stock path's error.
    let (result, seen) = dispatch("foreground", json!({"backend": "stock"}));
    assert!(result.is_err());
    assert!(seen.iter().all(|s| s.as_deref() == Some(SET)), "{seen:?}");
}

/// A set the call can't use (a relative path) fails the methods that connect, with the reason,
/// and connects nowhere.
#[test]
fn a_relative_set_fails_and_connects_nowhere() {
    let (open, seen) = fake_service();
    let mut s = crate::session::Session { ios: Session::with_opener(open), fake_env_set: Some(None), ..Default::default() };
    let err = crate::table::call(&mut s, "devices", &json!({"set": "sets/a", "platform": "ios"})).expect_err("relative");
    assert!(err.contains("absolute"), "{err}");
    let err =
        crate::table::call(&mut s, "tap", &json!({"set": "sets/a", "device": "409409A0-0000-4000-8000-000000000409", "x": 1, "y": 1}))
            .expect_err("relative");
    assert!(err.contains("absolute"), "{err}");
    assert!(seen.lock().expect("seen").is_empty());
}

/// The default set is the one the service has always used: `Context::open(None)` is
/// `Context::new()`'s set, `~/Library/Developer/CoreSimulator/Devices`, and a set's path is
/// the one asked for. Opening a set starts nothing (it reads or makes the set's plist).
#[test]
#[ignore = "asks the host simulator service (an e2e; unit tests never reach it, #4171)"]
fn the_default_set_is_unchanged_and_a_custom_set_is_the_path_asked_for() {
    let Ok(default) = Context::new() else {
        eprintln!("skipped: no simulator service on this host");
        return;
    };
    // CoreSimulator takes the account's home from the user database, not `$HOME`, which CI on a
    // self-hosted runner points at a per-job directory: compare the set's place under a home.
    assert!(
        default.set_path().starts_with("/Users/") && default.set_path().ends_with("/Library/Developer/CoreSimulator/Devices"),
        "{}",
        default.set_path()
    );
    assert_eq!(Context::open(None).expect("default set").set_path(), default.set_path());
    let dir = sim_core::scratch::Scratch::new("simee-409-set");
    std::fs::create_dir_all(&dir).expect("the set's directory (`create` makes it)");
    let custom = Context::open(Some(dir.to_str().expect("utf-8"))).expect("custom set");
    // The service names the set by its resolved path (`/var` is `/private/var` on macOS).
    assert_eq!(std::path::PathBuf::from(custom.set_path()), dir.canonicalize().expect("the set's directory, made"));
    assert!(custom.devices().expect("devices").is_empty(), "a new set has no devices");
    drop(custom);
}

/// #409: only `create` makes a device set's directory. A method that needs a device refuses a set
/// that doesn't exist, and none leaves a directory behind.
#[test]
fn only_create_makes_a_device_set() {
    let scratch = sim_core::scratch::Scratch::short("simee-409-missing");
    let root = scratch.join("root");
    let dir = root.join("set");
    let set = dir.display().to_string();
    let err = Context::open(Some(&set)).err().expect("a missing set is refused").to_string();
    assert!(err.contains(&set) && err.contains("doesn't exist") && err.contains("create"), "{err}");
    assert!(!root.exists(), "nothing made");
    let (open, seen) = fake_service();
    // `create` is admitted first: on the host's own memory and load it would be refused under
    // pressure before it made the directory, so the verdict is a fixed one.
    let mut s = crate::session::Session {
        ios: Session::with_opener(open),
        fake_env_set: Some(None),
        fake_host: Some(crate::methods::tests::fake_host(64, None)),
        ..Default::default()
    };
    let p = json!({"name": "farm-1", "device_type": "iPhone 17", "runtime": "iOS-27-2", "platform": "ios", "set": set});
    crate::table::call(&mut s, "create", &p).expect_err("the fake service refuses");
    assert!(dir.is_dir(), "create made the set");
    let real = dir.canonicalize().expect("real").display().to_string();
    assert_eq!(*seen.lock().expect("seen"), [Some(real)]);
}

/// #6025: before a namespace's first `create`, what the host has is read through the default set, and
/// the set has no devices. A call for one device is still refused, and nothing makes the directory.
#[test]
fn a_device_set_not_made_yet_lists_no_devices_and_the_hosts_runtimes() {
    let scratch = sim_core::scratch::Scratch::short("simee-6025");
    let set = scratch.join("root/set");
    let (_, seen) = fake_service();
    let asked = seen.clone();
    // As the service does: a set that isn't there is refused before it is asked.
    let open: Opener = Arc::new(move |set: Option<&str>| {
        asked.lock().expect("seen").push(set.map(str::to_owned));
        match set {
            Some(set) => service(Some(set)),
            None => Err("the default set was asked".to_owned()),
        }
    });
    let mut s = crate::session::Session {
        ios: Session::with_opener(open),
        fake_env_set: Some(Some(set.display().to_string())),
        fake_state_dir: Some(scratch.join("state")),
        ..Default::default()
    };
    let ios = json!({"platform": "ios"});
    for p in [ios.clone(), json!({"platform": "ios", "brief": true}), json!({"platform": "ios", "set": set})] {
        assert_eq!(crate::table::call(&mut s, "devices", &p), Ok(json!([])), "{p}");
    }
    assert_eq!(crate::table::call(&mut s, "devices_partial", &ios), Ok(json!({"devices": [], "missing": []})));
    assert!(seen.lock().expect("seen").is_empty(), "the service isn't asked for no devices");
    for method in ["runtimes", "device_types"] {
        let err = crate::table::call(&mut s, method, &ios).expect_err(method);
        assert!(err.contains("the default set was asked"), "{method}: {err}");
        assert_eq!(std::mem::take(&mut *seen.lock().expect("seen")), [None], "{method}");
    }
    for device in ["phone", "409409A0-0000-4000-8000-000000000409"] {
        let err = crate::table::call(&mut s, "boot", &json!({"platform": "ios", "device": device})).expect_err(device);
        assert!(err.contains("doesn't exist") && err.contains("`create` a device in it"), "{err}");
    }
    // A session or a pool is never told its devices are gone by a set that isn't there.
    let env = crate::methods::environment_set(&s);
    assert!(crate::methods::set_made(&env).expect_err("missing").contains("doesn't exist"));
    assert!(!scratch.join("root").exists(), "nothing makes it");
    // Nor by one that was mounted while its devices were listed.
    let mounted = crate::methods::listed_in(&env, || std::fs::create_dir_all(&set).map(|()| json!([])).map_err(|e| e.to_string()));
    assert!(mounted.expect_err("not there before").contains("doesn't exist") && !set.exists());
    std::fs::create_dir_all(&set).expect("set");
    assert_eq!(crate::methods::listed_in(&env, || Ok(json!([]))), Ok(json!([])));
    let unmounted = crate::methods::listed_in(&env, || std::fs::remove_dir(&set).map(|()| json!([])).map_err(|e| e.to_string()));
    assert!(unmounted.expect_err("not there after").contains("doesn't exist"));
    std::fs::create_dir_all(&set).expect("set");
    assert_eq!(crate::methods::set_made(&env), Ok(()));
    assert_eq!(crate::methods::set_made(&Ok(None)), Ok(()));
    // An unusable set is still an error.
    s.fake_env_set = Some(Some("sets/a".into()));
    assert!(crate::table::call(&mut s, "runtimes", &ios).expect_err("relative").contains("absolute"));
}

/// #4755: `devices` in a namespace with no simulator yet said "devices' links skipped" on stderr.
#[test]
fn a_device_set_not_made_yet_has_no_links_and_no_error() {
    let scratch = sim_core::scratch::Scratch::short("simee-4755");
    let set = scratch.join("set");
    let (open, seen) = fake_service();
    let mut s = Session::with_opener(open);
    s.use_set(Ok(Some(set.display().to_string())));
    assert_eq!(link_devices(&mut s).map(|d| d.len()), Ok(0));
    assert_eq!(link_pairs(&mut s).map(|p| p.len()), Ok(0));
    assert!(seen.lock().expect("seen").is_empty(), "the service isn't asked");
    // A set that is there and can't be opened is still an error.
    std::fs::create_dir_all(&set).expect("set");
    assert!(link_devices(&mut s).is_err() && link_pairs(&mut s).is_err());
}

#[test]
fn park_and_unpark_options_have_their_defaults() {
    assert_eq!(park_options(&json!({})), Ok(false));
    assert_eq!(unpark_options(&json!({})), Ok((true, Duration::from_secs(30))));
    assert!(unpark_options(&json!({"ready_timeout_s": -1})).is_err());
}

/// A session connects on the set of the call in hand, not the one of the call before.
#[test]
fn a_session_connects_on_each_calls_set() {
    let (open, seen) = fake_service();
    let mut s = Session::with_opener(open);
    s.use_set(Ok(Some("/a".into())));
    assert!(s.ctx().is_err());
    s.use_set(Ok(None));
    assert!(s.ctx().is_err());
    assert_eq!(*seen.lock().expect("seen"), [Some("/a".to_owned()), None]);
}

/// `rename` on a real simulator, in a temporary device set of its own (never the default
/// set, so no existing device is touched): renames, lists the new name, refuses a duplicate,
/// a reserved word and another device's UDID, then deletes the set.
/// `SIMEE_E2E_CREATE=1 cargo test -p simee-api rename_in_a_temporary_set -- --ignored --nocapture`.
#[test]
#[ignore = "creates and renames simulators in a temporary device set (SIMEE_E2E_CREATE=1)"]
fn rename_in_a_temporary_set() {
    if std::env::var_os("SIMEE_E2E_CREATE").is_none() {
        return;
    }
    let set = sim_core::scratch::Scratch::new("simee-608-set");
    /// Removes the set's directory however the test ends (its devices go with it).
    struct Spare(std::path::PathBuf);
    impl Drop for Spare {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _spare = Spare(set.to_path_buf());
    let set_path = set.display().to_string();
    // `delete` forgets the device's saved state: this process's, never the user's (#3107).
    crate::isolate_for_tests();
    let mut s = crate::session::Session::default();
    let ctx = s.ios.ctx().expect("service");
    let ty = ctx.device_types().expect("types").into_iter().find(|t| t.product_family == "iPhone").expect("an iPhone type");
    // One that runs the type: the last-listed iOS runtime can be a device-specific one (#2893).
    let runtimes = ctx.runtimes().expect("runtimes");
    let runtime = sim_core::device::default_runtime(&runtimes, ty.form_factor, Some(&ty.identifier)).expect("an iOS runtime").clone();
    let make = |s: &mut crate::session::Session, name: &str| {
        let p = json!({"name": name, "device_type": ty.identifier, "runtime": runtime.identifier, "platform": "ios", "set": set_path});
        crate::table::call(s, "create", &p).expect("create")["udid"].as_str().expect("udid").to_owned()
    };
    let (a, b) = (make(&mut s, "rename-a"), make(&mut s, "rename-b"));
    let rename = |s: &mut crate::session::Session, udid: &str, name: &str| {
        crate::table::call(s, "rename", &json!({"device": udid, "name": name, "platform": "ios", "set": set_path}))
    };
    let listed = |s: &mut crate::session::Session| -> Vec<(String, String)> {
        let all = crate::table::call(s, "devices", &json!({"platform": "ios", "set": set_path})).expect("devices");
        all.as_array()
            .expect("list")
            .iter()
            .map(|d| (d["udid"].as_str().expect("udid").to_owned(), d["name"].as_str().expect("name").to_owned()))
            .collect()
    };
    let r = rename(&mut s, &a, "  Renamed A ").expect("rename");
    assert_eq!((&r["device"], &r["name"], &r["previous"]), (&json!(a), &json!("Renamed A"), &json!("rename-a")), "{r}");
    let now = listed(&mut s);
    assert!(now.contains(&(a.clone(), "Renamed A".into())) && now.contains(&(b.clone(), "rename-b".into())), "{now:?}");
    // The duplicate (ignoring case), the reserved word, another device's UDID: each refused, with the reason.
    for (bad, why) in [("RENAMED a", "already named"), ("booted", "reserved"), (b.as_str(), "UDID"), ("a\u{200b}b", "invisible")] {
        let e = rename(&mut s, &b, bad).expect_err(bad);
        assert!(e.contains(why), "{bad:?} should fail with `{why}`: {e}");
    }
    assert_eq!(listed(&mut s).into_iter().find(|(u, _)| *u == b).map(|(_, n)| n), Some("rename-b".into()), "refusals change nothing");
    // Its own name in another case is its own business.
    assert_eq!(rename(&mut s, &a, "renamed a").expect("own name")["name"], "renamed a");
    for udid in [&a, &b] {
        crate::table::call(&mut s, "delete", &json!({"device": udid, "platform": "ios", "set": set_path})).expect("delete");
    }
    assert!(listed(&mut s).is_empty(), "the set is empty again");
}

/// A park goes by the simulator a call on `booted` found, not by what `booted` names when the
/// park asks (#5719): on one simulator in a device set of its own, booted, parked and deleted.
/// `SIMEE_E2E_CREATE=1 cargo test -p simee-api a_park_goes_by_the_simulator -- --ignored --nocapture`.
#[test]
#[ignore = "boots and parks a simulator in a temporary device set (SIMEE_E2E_CREATE=1)"]
fn a_park_goes_by_the_simulator_a_call_found() {
    use crate::park::{BOARD, Flight};
    use sim_core::platform::Platform;
    if std::env::var_os("SIMEE_E2E_CREATE").is_none() {
        return;
    }
    crate::isolate_for_tests();
    let set = sim_core::scratch::Scratch::new("simee-5719-set");
    let set_path = set.display().to_string();
    let mut s = crate::session::Session::default();
    let ctx = s.ios.ctx().expect("service");
    let ty = ctx.device_types().expect("types").into_iter().find(|t| t.product_family == "iPhone").expect("an iPhone type");
    let runtimes = ctx.runtimes().expect("runtimes");
    let runtime = sim_core::device::default_runtime(&runtimes, ty.form_factor, Some(&ty.identifier)).expect("an iOS runtime").clone();
    let p = json!({"name": "park-a", "device_type": ty.identifier, "runtime": runtime.identifier, "platform": "ios", "set": set_path});
    let made = crate::table::call(&mut s, "create", &p).expect("create");
    let udid = made["udid"].as_str().expect("udid").to_owned();
    /// Deletes the simulator however the test ends: `delete` continues a parked one and shuts it down.
    struct Spare(Value);
    impl Drop for Spare {
        fn drop(&mut self) {
            let mut s = crate::session::Session::default();
            let off = crate::table::call(&mut s, "shutdown", &self.0);
            let gone = crate::table::call(&mut s, "delete", &self.0);
            if gone.is_err() {
                eprintln!("the test's simulator is left: {}: {off:?}, {gone:?}", self.0);
            }
        }
    }
    let on = json!({"device": udid, "platform": "ios", "set": set_path});
    let _spare = Spare(on.clone());
    crate::table::call(&mut s, "boot", &on).expect("boot");
    let force = json!({"device": udid, "platform": "ios", "set": set_path, "force": true});
    let home = s.android.backend().avd_home().to_owned();

    // The call finds its device; `park` of that device then waits for it to end.
    let call = crate::park::board_call("logs", "booted", Some(set_path.clone()), Some(Platform::Ios), &home);
    s.ios.use_set(Ok(Some(set_path.clone())));
    assert_eq!(s.ios.udid(&json!({})), Ok(udid.clone()), "`booted` in the set");
    let e = crate::table::call(&mut s, "park", &force).expect_err("its call would freeze");
    assert!(e.contains("busy: `logs` running on it"), "{e}");
    drop(call);

    // Calls that aren't on it, though `booted` names it in their set: one that found another
    // simulator (this one booted since), and an Android one.
    let flight = |platform, device| Flight {
        method: "logs".into(),
        query: "booted".into(),
        set: Some(set_path.clone()),
        platform,
        device,
        avd_home: home.clone(),
    };
    let other = (Platform::Ios, "A1B2C3D4-0000-0000-0000-000000000000".to_owned());
    let _first = BOARD.board(flight(None, Some(other)), Duration::from_secs(1));
    let _android = BOARD.board(flight(Some(Platform::Android), None), Duration::from_secs(1));
    let parked = crate::table::call(&mut s, "park", &force).expect("no call is on it");
    assert!(parked["stopped"].as_u64().is_some_and(|n| n > 0), "{parked}");

    // A call about a device type leaves it parked, with `booted` its only simulator.
    let store = crate::park::Store::default_store().expect("store");
    crate::table::call(&mut s, "scene_describe", &json!({"body": "iPhone-17-Pro"})).expect("describe");
    assert!(matches!(store.read(&udid), Ok(Some(_))), "still parked");
    let unparked = crate::table::call(&mut s, "unpark", &on).expect("unpark");
    assert_eq!(unparked["parked"], true, "{unparked}");
}

/// A session that stays open (as `simee serve`'s does) finds a device by UDID and name, then
/// misses it under its old name once another process renames it and under its UDID once that
/// deletes it: the lookup reads the service's live device set, never a copy of its own.
/// `SIMEE_E2E_CREATE=1 cargo test -p simee-api renamed_or_deleted -- --ignored --nocapture`.
#[test]
#[ignore = "creates, renames and deletes a simulator (SIMEE_E2E_CREATE=1)"]
fn a_renamed_or_deleted_device_misses_the_session_lookup() {
    if std::env::var_os("SIMEE_E2E_CREATE").is_none() {
        return;
    }
    /// Deletes the test's simulator however the test ends.
    struct Spare(String);
    impl Drop for Spare {
        fn drop(&mut self) {
            let _ = std::process::Command::new("xcrun").args(["simctl", "delete", &self.0]).output();
        }
    }
    let simctl = |args: &[&str]| {
        let out = std::process::Command::new("xcrun").arg("simctl").args(args).output().expect("simctl");
        assert!(out.status.success(), "simctl {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    /// How long `ok` held after the change, polling: the service tells this process about
    /// another's change asynchronously.
    fn settles(mut ok: impl FnMut() -> bool) -> Duration {
        let start = std::time::Instant::now();
        while !ok() {
            assert!(start.elapsed() < Duration::from_secs(10), "still stale after 10 s");
            std::thread::sleep(Duration::from_millis(5));
        }
        start.elapsed()
    }
    let mut s = Session::default();
    let ctx = s.ctx().expect("service");
    let ty = ctx.device_types().expect("types").into_iter().find(|t| t.product_family == "iPhone").expect("an iPhone type");
    // One that runs the type: the last-listed iOS runtime can be a device-specific one (#2893).
    let runtimes = ctx.runtimes().expect("runtimes");
    let runtime = sim_core::device::default_runtime(&runtimes, ty.form_factor, Some(&ty.identifier)).expect("an iOS runtime").clone();
    let (name, renamed) = (format!("simee-lookup-{}", std::process::id()), format!("simee-lookup-{}-renamed", std::process::id()));
    let udid = ctx.create(&name, &ty.identifier, &runtime.identifier).expect("create").udid();
    let _spare = Spare(udid.clone());
    let lookup = |s: &mut Session, q: &str| s.device(&json!({"device": q})).map(|d| d.info());
    let as_named = |s: &mut Session, q: &str| lookup(s, q).map(|i| (i.udid, i.name));
    assert_eq!(as_named(&mut s, &udid), Ok((udid.clone(), name.clone())));
    assert_eq!(as_named(&mut s, &udid.to_ascii_lowercase()), Ok((udid.clone(), name.clone())), "any case");
    assert_eq!(as_named(&mut s, &name), Ok((udid.clone(), name.clone())));

    simctl(&["rename", &udid, &renamed]);
    let took = settles(|| lookup(&mut s, &name).is_err());
    assert_eq!(lookup(&mut s, &name).map(|i| i.udid), Err(format!("no device matches `{name}`")));
    assert_eq!(as_named(&mut s, &renamed), Ok((udid.clone(), renamed.clone())));
    assert_eq!(as_named(&mut s, &udid), Ok((udid.clone(), renamed.clone())), "by UDID, the new name");
    eprintln!("rename seen after {took:?}");

    simctl(&["delete", &udid]);
    let took = settles(|| lookup(&mut s, &udid).is_err());
    assert_eq!(lookup(&mut s, &udid).map(|i| i.udid), Err(format!("no device matches `{udid}`")));
    assert!(lookup(&mut s, &renamed).is_err());
    eprintln!("delete seen after {took:?}");
}

/// `processes`, `connections`, `kill`, `network_state`'s `boot_injected` check and the audio
/// settings spawn nothing on the host. Measured in a process of its own (every child any test
/// thread reaps counts), by the summed lifetime of the children it waited for.
#[test]
fn device_introspection_spawns_nothing() {
    let out = std::process::Command::new(std::env::current_exe().expect("exe"))
        .args(["ios::tests::device_introspection_spawns_nothing_here", "--exact", "--ignored", "--nocapture", "--test-threads=1"])
        .env("SIMEE_SPAWN_CHECK", "1")
        .output()
        .expect("run the check");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && stdout.contains("1 passed"), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
#[ignore = "run by device_introspection_spawns_nothing in a process of its own"]
fn device_introspection_spawns_nothing_here() {
    if std::env::var_os("SIMEE_SPAWN_CHECK").is_none() {
        return;
    }
    let me = std::process::id() as i32;
    let reaped = || sim_coresim::procs::usage(me).expect("own usage").reaped_children_ns;
    let before = reaped();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
    let port = listener.local_addr().expect("addr").port();
    // This process as a device's tree: it is its root and has no children.
    let tree = sim_coresim::procs::tree(me);
    assert_eq!(tree, vec![me]);

    let rows = processes_in(&tree);
    assert_eq!(rows.len(), 1);
    let exe = std::env::current_exe().expect("exe").canonicalize().expect("canonical");
    assert_eq!((rows[0].pid, rows[0].ppid, Path::new(&rows[0].path)), (me, std::os::unix::process::parent_id() as i32, exe.as_path()));
    assert!(rows[0].rss_kb > 0);
    let conns = connections_in(&tree, false);
    assert!(
        conns.iter().any(|c| c.pid == me && c.protocol == "TCP" && c.local == format!("127.0.0.1:{port}") && c.state == "LISTEN"),
        "{conns:?}"
    );
    assert_eq!(kill_in(&tree, i64::from(me), 0), Ok(Value::Null));
    assert_eq!(kill_in(&tree, 1, 0), Err("pid 1 is not a process of this device".into()));
    assert_eq!(kill_in(&tree, 1 << 40, 0), Err(format!("pid {} is not a process of this device", 1i64 << 40)));
    assert!(kill_in(&tree, i64::from(me), 1 << 40).expect_err("bad signal").starts_with(&format!("kill {me} failed")));
    assert!(!springboard_boots_with(&tree, "/x/netshape.dylib", "/x/u.conf"));
    assert!(device_tree("00000000-0000-0000-0000-000000000000").expect_err("no device").contains("is the device booted?"));
    let data = std::env::temp_dir().join(format!("simee-spawn-check-{me}"));
    let settings = sim_audio::settings_path(&data);
    std::fs::create_dir_all(settings.parent().expect("parent")).expect("dir");
    std::fs::write(&settings, "<plist version=\"1.0\"><dict><key>sim_volume</key><integer>60</integer></dict></plist>").expect("write");
    sim_audio::set_volume(&data, 30).expect("volume");
    assert_eq!(sim_audio::settings(&data).expect("read")["sim_volume"], 30);
    std::fs::remove_dir_all(&data).ok();

    assert_eq!(reaped(), before, "a child was spawned and waited for");
    assert!(sim_coresim::procs::children(me).is_empty(), "a child is still running");
    // The check sees a spawn: one short child moves it.
    std::process::Command::new("/usr/bin/true").status().expect("true");
    assert!(reaped() > before);
}

/// The kernel's own records, for executable paths of every length mod 8 and an empty argv[0]:
/// the padding after the path is skipped exactly, so "" stays argv[0] and FOO stays in the
/// environment.
#[test]
fn procargs_of_live_processes_keep_an_empty_argv0() {
    use std::os::unix::process::CommandExt;
    let dir = sim_core::scratch::Scratch::new("simee-procargs");
    std::fs::create_dir_all(&dir).expect("dir");
    for n in 1..=8 {
        let link = dir.join("s".repeat(n));
        std::os::unix::fs::symlink("/bin/sleep", &link).expect("symlink");
        let mut child = std::process::Command::new(&link).arg0("").arg("30").env_clear().env("FOO", "bar").spawn().expect("spawn");
        let pid = child.id() as i32;
        // Read once exec has replaced the forked image (its path is the link's).
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let args = loop {
            let a = sim_coresim::procs::procargs(pid).and_then(|b| sim_debug::process::ProcArgs::parse(&b));
            if a.as_ref().is_some_and(|a| a.exec_path == link.to_str().expect("utf-8")) || std::time::Instant::now() > deadline {
                break a.expect("procargs");
            }
            sleep(Duration::from_millis(5));
        };
        child.kill().ok();
        child.wait().ok();
        assert_eq!(args.exec_path, link.to_str().expect("utf-8"));
        assert_eq!(args.argv, vec![String::new(), "30".into()], "path of {} bytes", args.exec_path.len());
        assert_eq!(args.var("FOO"), Some("bar"), "{args:?}");
    }
}

#[test]
fn the_tracer_is_inserted_after_what_a_launch_already_inserts() {
    let lib = Path::new("/cache/uitrace-00.dylib");
    let mut env = vec![("A".to_owned(), "b".to_owned())];
    insert_library(&mut env, lib).expect("insert");
    assert_eq!(env[1], ("DYLD_INSERT_LIBRARIES".to_owned(), "/cache/uitrace-00.dylib".to_owned()));
    // With the shaper (`shaped`), both are inserted, the shaper first.
    let mut env = vec![("DYLD_INSERT_LIBRARIES".to_owned(), "/cache/netshape.dylib".to_owned())];
    insert_library(&mut env, lib).expect("insert");
    assert_eq!(env, [("DYLD_INSERT_LIBRARIES".to_owned(), "/cache/netshape.dylib:/cache/uitrace-00.dylib".to_owned())]);
    let mut env = vec![("DYLD_INSERT_LIBRARIES".to_owned(), String::new())];
    insert_library(&mut env, lib).expect("insert");
    assert_eq!(env[0].1, "/cache/uitrace-00.dylib");
    // dyld would split a path with a colon into two.
    assert!(insert_library(&mut env, Path::new("/a:b/x.dylib")).expect_err("colon").contains("dyld splits"));
}

/// A relaunch keeps the app's arguments and its inserted libraries (the shaper), drops an older
/// tracer and the rest of its environment, and inserts the tracer last.
#[test]
fn a_relaunch_keeps_the_arguments_and_the_shaper() {
    let running = sim_debug::process::ProcArgs {
        exec_path: "/data/App.app/App".into(),
        argv: vec!["/data/App.app/App".into(), "-autodrive".into(), "1".into()],
        env: vec![
            "TMPDIR=/data/tmp/".into(),
            "DYLD_INSERT_LIBRARIES=/cache/netshape.dylib:/cache/uitrace-0f.dylib".into(),
            "SIMEE_NETSHAPE=/state/netshape/UDID.json".into(),
            "HOME=/data".into(),
        ],
    };
    let (args, env) = relaunch_launch(&running, Path::new("/cache/uitrace-00.dylib")).expect("launch");
    assert_eq!(args, ["-autodrive", "1"]);
    assert_eq!(
        env,
        [
            ("DYLD_INSERT_LIBRARIES".to_owned(), "/cache/netshape.dylib:/cache/uitrace-00.dylib".to_owned()),
            ("SIMEE_NETSHAPE".to_owned(), "/state/netshape/UDID.json".to_owned()),
        ]
    );
    let (args, env) = relaunch_launch(&sim_debug::process::ProcArgs::default(), Path::new("/cache/uitrace-00.dylib")).expect("launch");
    assert!(args.is_empty());
    assert_eq!(env, [("DYLD_INSERT_LIBRARIES".to_owned(), "/cache/uitrace-00.dylib".to_owned())]);
}

/// A relaunch of an app launched with a mic source carries the shim's variables, as `launch` set them.
#[test]
fn a_relaunch_keeps_the_shim_settings() {
    let running = sim_debug::process::ProcArgs {
        exec_path: "/data/App.app/App".into(),
        argv: vec!["/data/App.app/App".into()],
        env: vec![
            "DYLD_INSERT_LIBRARIES=/cache/app_shim-1.dylib".into(),
            "SIMEE_APP_SHIM_MIC_DIR=/data/mic".into(),
            "SIMEE_APP_SHIM_BUNDLE=com.example.a".into(),
        ],
    };
    let (_, env) = relaunch_launch(&running, Path::new("/cache/uitrace-00.dylib")).expect("launch");
    assert!(env.contains(&("SIMEE_APP_SHIM_MIC_DIR".to_owned(), "/data/mic".to_owned())));
    assert!(env.contains(&("SIMEE_APP_SHIM_BUNDLE".to_owned(), "com.example.a".to_owned())));
}

/// `ui_updates` against a booted device: launches `SIMEE_UI_UPDATES_APP` (a SwiftUI app
/// installed on `SIMEE_UI_UPDATES_UDID`, in the device set `SIMEE_UI_UPDATES_SET` when given)
/// with the tracer, measures `SIMEE_UI_UPDATES_SECONDS` (2), and prints the result.
/// `SIMEE_UI_UPDATES_ARGS` are the app's arguments, `SIMEE_UI_UPDATES_SOURCE` the source.
/// `SIMEE_UI_UPDATES_EXPECT=View:n,…` checks counts (the research note's sample app with
/// `-autodrive 1` evaluates `CounterLabel` 4 times a second).
#[test]
#[ignore = "measures a SwiftUI app on a booted device (SIMEE_UI_UPDATES_UDID, SIMEE_UI_UPDATES_APP)"]
fn ui_updates_on_a_device() {
    let (Ok(udid), Ok(app)) = (std::env::var("SIMEE_UI_UPDATES_UDID"), std::env::var("SIMEE_UI_UPDATES_APP")) else { return };
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let seconds: f64 = var("SIMEE_UI_UPDATES_SECONDS").map_or(2.0, |s| s.parse().expect("seconds"));
    let source = var("SIMEE_UI_UPDATES_SOURCE").unwrap_or_else(|| "trace".to_owned());
    let args: Vec<String> = var("SIMEE_UI_UPDATES_ARGS").map(|a| a.split(' ').map(str::to_owned).collect()).unwrap_or_default();
    let mut s = Session::default();
    s.use_set(Ok(var("SIMEE_UI_UPDATES_SET")));

    // Not launched with the tracer: refused, with the fix.
    call(&mut s, "launch", &json!({"device": udid, "bundle_id": app, "args": args})).expect("launch");
    std::thread::sleep(std::time::Duration::from_secs(2));
    if source == "trace" {
        let e = call(&mut s, "ui_updates", &json!({"device": udid, "app": app, "duration_s": 0.2})).expect_err("no tracer");
        assert!(e.contains("ui_trace: true") && e.contains("relaunch: true"), "{e}");
    }

    let launched = call(&mut s, "launch", &json!({"device": udid, "bundle_id": app, "args": args, "ui_trace": true})).expect("launch");
    assert!(launched["pid"].as_i64().is_some_and(|p| p > 0), "{launched}");
    std::thread::sleep(std::time::Duration::from_secs(3));
    let began = Instant::now();
    let r =
        call(&mut s, "ui_updates", &json!({"device": udid, "app": app, "duration_s": seconds, "source": source})).expect("ui_updates");
    let took = began.elapsed();
    println!("UI_UPDATES {}", serde_json::to_string(&r).expect("json"));
    println!("UI_UPDATES_CALL_MS {}", took.as_millis());
    assert_eq!(
        (r["platform"].as_str(), r["framework"].as_str(), r["source"].as_str()),
        (Some("ios"), Some("swiftui"), Some(source.as_str()))
    );
    let window = r["duration_ms"].as_f64().expect("duration_ms");
    assert!((window - seconds * 1000.0).abs() < 1500.0, "window {window} ms of {seconds} s");
    if let Some(expect) = var("SIMEE_UI_UPDATES_EXPECT") {
        for pair in expect.split(',') {
            let (name, per_second) = pair.split_once(':').expect("View:n");
            let per_second: f64 = per_second.parse().expect("n");
            let got = r["nodes"]
                .as_array()
                .expect("nodes")
                .iter()
                .find(|n| n["name"] == name)
                .map_or(0.0, |n| n["updates"].as_f64().expect("updates"));
            let want = per_second * window / 1000.0;
            assert!((got - want).abs() <= 1.0 + want * 0.02, "{name}: {got} updates in {window} ms, {per_second}/s expected ({want})");
        }
    }
    // A second window right away works, and leaves nothing behind.
    let again = call(&mut s, "ui_updates", &json!({"device": udid, "app": app, "duration_s": 0.3, "source": source})).expect("again");
    assert!(again["duration_ms"].as_u64().is_some());
    call(&mut s, "terminate", &json!({"device": udid, "bundle_id": app})).expect("terminate");
}

/// Records sim-debug's libproc fixtures from a booted device: its tree read through libproc
/// with `ps` (processes), and its sockets with `lsof` (connections), each between two reads
/// that agree. The user's home and every non-loopback address are rewritten.
/// `SIMEE_FIXTURE_UDID=<udid> SIMEE_FIXTURE_DIR=crates/sim-debug/fixtures cargo test -p simee-api
/// record_libproc_fixtures -- --ignored`; with `SIMEE_FIXTURE_INJECTED=1`, SpringBoard's
/// `KERN_PROCARGS2` record too (on a device booted with `network_shape {inject:"boot"}`).
#[test]
#[ignore = "records fixtures from a booted device (SIMEE_FIXTURE_UDID, SIMEE_FIXTURE_DIR)"]
fn record_libproc_fixtures() {
    let (Ok(udid), Ok(dir)) = (std::env::var("SIMEE_FIXTURE_UDID"), std::env::var("SIMEE_FIXTURE_DIR")) else { return };
    let dir = Path::new(&dir);
    let home = std::env::var("HOME").expect("HOME");
    let private = |s: &str| s.replace(&format!("{home}/"), "/Users/user/");
    let run = |program: &str, args: &[&str]| {
        String::from_utf8(std::process::Command::new(program).args(args).output().expect(program).stdout).expect("utf-8")
    };

    let read = || {
        let tree = device_tree(&udid).expect("tree");
        let samples: Vec<_> = tree.iter().filter_map(|&pid| sample(pid)).collect();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("now").as_secs();
        (now, samples)
    };
    let pids = |s: &[sim_debug::process::Sample]| s.iter().map(|x| x.pid).collect::<std::collections::BTreeSet<_>>();
    let (now, samples, ps) = (0..20)
        .find_map(|_| {
            let (now, a) = read();
            let ps = run("/bin/ps", &["-Ao", "pid=,ppid=,pcpu=,rss=,etime=,comm="]);
            let (_, b) = read();
            (pids(&a) == pids(&b)).then_some((now, a, ps))
        })
        .expect("two reads agreed");
    let tree = pids(&samples);
    let mut tsv = format!("now {now}\n");
    for s in &samples {
        tsv.push_str(&format!("{}\t{}\t{}\t{}\t{}\t{}\n", s.pid, s.ppid, s.cpu_usage, s.resident_bytes, s.start_s, private(&s.path)));
    }
    let ps: String = ps
        .lines()
        .filter(|l| l.split_whitespace().next().and_then(|p| p.parse().ok()).is_some_and(|p: i32| tree.contains(&p)))
        .map(|l| format!("{}\n", private(l)))
        .collect();
    std::fs::write(dir.join("ios27.2-processes.libproc.tsv"), tsv).expect("write");
    std::fs::write(dir.join("ios27.2-processes.ps.txt"), ps).expect("write");

    let raw = || {
        let tree = device_tree(&udid).expect("tree");
        let mut out = Vec::new();
        for &pid in &tree {
            let name = sim_coresim::procs::name(pid).unwrap_or_default();
            out.extend(sim_coresim::procs::sockets(pid).into_iter().map(|s| (pid, name.clone(), s)));
        }
        (tree, out)
    };
    let (sockets, lsof) = (0..20)
        .find_map(|_| {
            let (tree, a) = raw();
            let list = tree.iter().map(i32::to_string).collect::<Vec<_>>().join(",");
            let lsof = run("/usr/sbin/lsof", &["-nP", "-a", "-i", "-p", &list, "-F", "pcPnT"]);
            let (_, b) = raw();
            (a == b).then_some((a, lsof))
        })
        .expect("two reads agreed");
    // Every address but loopback and unspecified ones, to documentation ranges, the same way
    // in both files.
    let mut map: std::collections::HashMap<std::net::IpAddr, std::net::IpAddr> = std::collections::HashMap::new();
    let mut hide = |ip: std::net::IpAddr| {
        if ip.is_loopback() || ip.is_unspecified() {
            return ip;
        }
        let n = map.len() as u16 + 1;
        *map.entry(ip).or_insert_with(|| match ip {
            std::net::IpAddr::V4(_) => std::net::IpAddr::from([192, 0, 2, n as u8]),
            std::net::IpAddr::V6(_) => std::net::IpAddr::from([0x2001, 0xdb8, 0, 0, 0, 0, 0, n]),
        })
    };
    let mut hide_addr = |a: std::net::SocketAddr| std::net::SocketAddr::new(hide(a.ip()), a.port());
    let mut tsv = String::new();
    for (pid, name, s) in &sockets {
        let (local, remote) = (hide_addr(s.local), hide_addr(s.remote));
        tsv.push_str(&format!("{pid}\t{name}\t{}\t{}\t{local}\t{remote}\t{}\n", s.fd, s.protocol, s.tcp_state.unwrap_or(-1)));
    }
    let hide_endpoint = |e: &str, map: &std::collections::HashMap<std::net::IpAddr, std::net::IpAddr>| {
        let (host, port) = e.rsplit_once(':').expect("host:port");
        let ip: Option<std::net::IpAddr> = host.trim_start_matches('[').trim_end_matches(']').parse().ok();
        match ip.and_then(|ip| map.get(&ip)) {
            Some(std::net::IpAddr::V6(v6)) => format!("[{v6}]:{port}"),
            Some(v4) => format!("{v4}:{port}"),
            None => e.to_owned(),
        }
    };
    let lsof: String = lsof
        .lines()
        .map(|l| match l.strip_prefix('n') {
            Some(n) => format!("n{}\n", n.split("->").map(|e| hide_endpoint(e, &map)).collect::<Vec<_>>().join("->")),
            None => format!("{l}\n"),
        })
        .collect();
    std::fs::write(dir.join("ios27.2-connections.libproc.tsv"), tsv).expect("write");
    std::fs::write(dir.join("ios27.2-connections.lsof.txt"), lsof).expect("write");

    if std::env::var_os("SIMEE_FIXTURE_INJECTED").is_some() {
        let tree = device_tree(&udid).expect("tree");
        let sb = tree
            .iter()
            .copied()
            .find(|&p| sim_coresim::procs::proc(p).is_some_and(|p| p.name() == "SpringBoard"))
            .expect("SpringBoard");
        let buf = sim_coresim::procs::procargs(sb).expect("procargs");
        let args = sim_debug::process::ProcArgs::parse(&buf).expect("parse");
        // The record's own layout, with only the variables the check reads (and the user's home
        // rewritten): argc, the path, padding, argv, the environment, then apple[] dropped.
        let mut out = (args.argv.len() as i32).to_ne_bytes().to_vec();
        let path = private(&args.exec_path);
        out.extend_from_slice(path.as_bytes());
        // Its NUL and the kernel's padding to a multiple of 8 bytes.
        out.resize(4 + (path.len() + 1).next_multiple_of(8), 0);
        let keep = ["DYLD_INSERT_LIBRARIES=", "SIMEE_NETSHAPE=", "HOME=", "CFFIXED_USER_HOME=", "SIMULATOR_UDID="];
        let env = args.env.iter().filter(|e| keep.iter().any(|k| e.starts_with(k)));
        for s in args.argv.iter().chain(env) {
            out.extend_from_slice(private(s).as_bytes());
            out.push(0);
        }
        out.push(0);
        std::fs::write(dir.join("ios27.2-springboard-injected.procargs"), out).expect("write");
        eprintln!("SpringBoard {sb}: {:?}", args.var("DYLD_INSERT_LIBRARIES"));
    }
    eprintln!("{} processes, {} sockets recorded", samples.len(), sockets.len());
}

#[test]
fn a_terminate_of_an_app_that_isnt_running_is_not_a_failure() {
    assert!(terminate_found_nothing("terminate failed: found nothing to terminate"));
    assert!(terminate_found_nothing("terminate failed: No such process"));
    assert!(!terminate_found_nothing("terminate failed: the device isn't booted"));
    assert!(!terminate_found_nothing(""));
}

fn being_updated_error() -> sim_coresim::Error {
    sim_coresim::Error::Service {
        op: "launch",
        message: "SpringBoard holds dev.simee.tiny as being updated (LaunchServicesDataMismatch), ... Reboot the device".into(),
    }
}

#[test]
fn a_launch_refused_as_being_updated_fails_at_once_until_the_device_reboots() {
    let mut b = BeingUpdated::default();
    let t0 = Instant::now();
    b.note("U", "dev.simee.tiny", &being_updated_error(), t0, || Some(41));
    let refused = b.refusal("U", "dev.simee.tiny", t0 + Duration::from_secs(5), || Some(41)).expect("remembered");
    assert!(refused.starts_with("launch failed: SpringBoard holds dev.simee.tiny as being updated"), "{refused}");
    assert!(refused.contains("refused this launch 5 s ago in this boot"), "{refused}");
    assert!(b.refusal("U", "dev.simee.other", t0, || panic!("an app not listed never asks for the boot")).is_none());
    assert!(b.refusal("V", "dev.simee.tiny", t0, || panic!("nor does another device")).is_none());
    assert!(b.refusal("U", "dev.simee.tiny", t0 + Duration::from_secs(6), || Some(77)).is_none(), "rebooted: ask the device");
    assert!(b.refusal("U", "dev.simee.tiny", t0 + Duration::from_secs(7), || Some(41)).is_none(), "and forgotten");
}

#[test]
fn a_remembered_refusal_is_asked_again_after_a_minute_or_when_the_device_is_down() {
    let mut b = BeingUpdated::default();
    let t0 = Instant::now();
    b.note("U", "dev.simee.tiny", &being_updated_error(), t0, || Some(41));
    assert!(b.refusal("U", "dev.simee.tiny", t0 + BEING_UPDATED_RECHECK, || Some(41)).is_none());
    b.note("U", "dev.simee.tiny", &being_updated_error(), t0, || Some(41));
    assert!(b.refusal("U", "dev.simee.tiny", t0, || None).is_none(), "shut down");
    b.note("U", "dev.simee.tiny", &being_updated_error(), t0, || None);
    assert!(b.0.is_empty(), "no boot to tie it to: nothing remembered");
}

#[test]
fn only_springboards_being_updated_refusal_is_remembered() {
    let mut b = BeingUpdated::default();
    let t0 = Instant::now();
    let other = sim_coresim::Error::Service { op: "launch", message: "Simulator device failed to launch dev.simee.tiny.".into() };
    b.note("U", "dev.simee.tiny", &other, t0, || panic!("not asked for another error"));
    let install = sim_coresim::Error::Service { op: "install", message: "LaunchServicesDataMismatch".into() };
    b.note("U", "dev.simee.tiny", &install, t0, || Some(41));
    assert!(b.0.is_empty());
    assert!(is_being_updated(&being_updated_error()));
    assert!(!is_being_updated(&sim_coresim::Error::Invalid("LaunchServicesDataMismatch".into())));
}

#[test]
fn the_slim_profile_keeps_what_automobile_needs() {
    let slim = profile("slim").expect("slim");
    let mut seen = std::collections::HashSet::new();
    for label in slim.disabled {
        assert!(seen.insert(label), "{label} twice");
        assert!(label.starts_with("com.apple.") && !label.contains(['\'', ' ', ';']), "{label}");
    }
    for kept in [
        "com.apple.SpringBoard",
        "com.apple.backboardd",
        "com.apple.InputUI",
        "com.apple.AccessibilityUIServer",
        "com.apple.mobile.installd",
        "com.apple.lsd",
        "com.apple.runningboardd",
        "com.apple.tccd",
        "com.apple.locationd",
        "com.apple.sharingd",
        "com.apple.WebBookmarks.webbookmarksd",
        "com.apple.assetsd",
        "com.apple.syslogd",
        "com.apple.usernotificationsd",
    ] {
        assert!(!slim.disabled.contains(&kept), "{kept} is needed");
    }
    assert_eq!(profile("tiny").expect_err("unknown"), "unknown profile `tiny` (slim, slim-wallpaper, automobile)");
}

/// The in-device jobs simee's own methods reach (launchd labels of the iOS 27.2 runtime's
/// LaunchDaemons and LaunchAngels), by method.
const NEEDED_BY_METHODS: &[(&str, &[&str])] = &[
    ("carplay", &["com.apple.carkitd", "com.apple.CarPlayApp", "com.apple.SpringBoard"]),
    ("location", &["com.apple.locationd"]),
    ("privacy", &["com.apple.tccd", "com.apple.SpringBoard"]),
    ("push", &["com.apple.apsd", "com.apple.usernotificationsd", "com.apple.SpringBoard"]),
    ("notification_post", &["com.apple.apsd", "com.apple.usernotificationsd", "com.apple.SpringBoard"]),
    ("appearance", &["com.apple.SpringBoard", "com.apple.backboardd", "com.apple.cfprefsd.xpc.daemon"]),
    ("keyboard_language", &["com.apple.TextInput.kbd", "com.apple.InputUI", "com.apple.cfprefsd.xpc.daemon"]),
    ("hardware_keyboard", &["com.apple.InputUI", "com.apple.backboardd"]),
    ("keyboard_layout", &["com.apple.TextInput.kbd", "com.apple.InputUI", "com.apple.cfprefsd.xpc.daemon", "com.apple.notifyd"]),
    ("type", &["com.apple.InputUI", "com.apple.TextInput.kbd", "com.apple.backboardd", "com.apple.pasteboard.pasted"]),
    ("open_url", &["com.apple.lsd", "com.apple.WebBookmarks.webbookmarksd", "com.apple.SpringBoard", "com.apple.swcd"]),
    ("app_links", &["com.apple.swcd"]),
    ("biometric", &["com.apple.notifyd", "com.apple.CoreAuthentication.daemon", "com.apple.SpringBoard"]),
    ("status_bar", &["com.apple.SpringBoard", "com.apple.systemstatusd"]),
    ("clear_status_bar", &["com.apple.SpringBoard", "com.apple.systemstatusd"]),
    ("notify", &["com.apple.notifyd"]),
    ("memory_warning", &["com.apple.notifyd"]),
    ("reset_keychain", &["com.apple.securityd"]),
    ("keychain_items", &["com.apple.securityd"]),
    ("defaults_read", &["com.apple.cfprefsd.xpc.daemon"]),
    ("defaults_write", &["com.apple.cfprefsd.xpc.daemon"]),
    ("install", &["com.apple.mobile.installd", "com.apple.lsd"]),
    ("launch", &["com.apple.runningboardd", "com.apple.SpringBoard"]),
    ("apps", &["com.apple.mobile.installd", "com.apple.lsd"]),
    ("logs", &["com.apple.syslogd", "com.apple.logd"]),
    ("network_shape", &["com.apple.configd_sim", "com.apple.nsurlsessiond"]),
    ("audio_volume", &["com.apple.audio.systemsoundserver-simd"]),
    ("content_size", &["com.apple.cfprefsd.xpc.daemon", "com.apple.SpringBoard"]),
];

#[test]
fn the_slim_profile_keeps_what_simee_methods_need() {
    let slim = profile("slim").expect("slim");
    for (method, jobs) in NEEDED_BY_METHODS {
        assert!(crate::table::methods().iter().any(|(m, ..)| m == method), "`{method}` is a method");
        for job in *jobs {
            assert!(!slim.disabled.contains(job), "`{method}` needs {job}");
        }
    }
}

#[test]
fn the_shaper_is_resolved_once_for_the_whole_plan() {
    let calls = std::cell::Cell::new(0);
    let resolve = || {
        calls.set(calls.get() + 1);
        Ok(vec![(sim_netshape::Sdk::Ios, std::path::PathBuf::from("/cache/netshape.dylib"))])
    };
    let plan = boot_plan(&json!({"shaped": true}), 8, true, resolve).expect("plan");
    assert_eq!(calls.get(), 1);
    let ios = "com.apple.CoreSimulator.SimRuntime.iOS-26-5";
    assert_eq!(shaper_for(&plan.shapers, ios), Ok(Path::new("/cache/netshape.dylib")), "every worker uses this path");
    let plan = boot_plan(&json!({}), 1, false, || Err("not built".into())).expect("unshaped plans don't build it");
    assert!(plan.shapers.is_empty());
    assert_eq!(boot_plan(&json!({"shaped": true}), 1, false, || Err("clang failed".into())).expect_err("build error"), "clang failed");
}

#[test]
fn a_mixed_boot_many_gets_one_shaper_per_runtime_sdk() {
    use sim_netshape::Sdk;
    let rt = "com.apple.CoreSimulator.SimRuntime.";
    let (ios, tv, ios18) = (format!("{rt}iOS-26-5"), format!("{rt}tvOS-26-5"), format!("{rt}iOS-18-0"));
    let sdks = shaper_sdks([ios.as_str(), tv.as_str(), ios18.as_str()]).expect("sdks");
    assert_eq!(sdks, [Sdk::Ios, Sdk::Tvos], "each SDK once, the Apple TV's included");
    let shapers: Shapers = sdks.iter().map(|&s| (s, std::path::PathBuf::from(format!("/cache/{s:?}.dylib")))).collect();
    assert_eq!(shaper_for(&shapers, &tv), Ok(Path::new("/cache/Tvos.dylib")), "the Apple TV gets the tvOS build");
    assert_eq!(shaper_for(&shapers, &ios18), Ok(Path::new("/cache/Ios.dylib")));
    // A set with a runtime that has no shaper is refused before anything boots.
    assert!(shaper_sdks([ios.as_str(), &format!("{rt}watchOS-26-5")]).is_err());
    assert!(shaper_for(&shapers[..1], &tv).is_err(), "a device whose SDK wasn't built fails, not given the wrong build");
}

#[test]
fn one_apps_profile_says_when_web_views_are_missed() {
    let app = sim_netshape::Profile { bundle_id: Some("com.example.app".into()), offline: true, ..Default::default() };
    assert!(web_view_warning(&app, false).is_some_and(|w| w.starts_with("`com.example.app`'s web views") && w.contains("boot")));
    assert_eq!(web_view_warning(&app, true), None);
    assert_eq!(web_view_warning(&sim_netshape::Profile { offline: true, ..Default::default() }, false), None);
}

#[test]
fn network_shape_preflights_first_and_only_on_a_booted_device() {
    use ShapeStep::{Inject, Preflight, Proxy, WriteProfile};
    // A shut-down device given inject "boot" is booted with the shaper: nothing runs in it first.
    assert_eq!(shape_steps("boot", false, false, false), [WriteProfile, Inject]);
    assert_eq!(shape_steps("boot", true, false, false), [WriteProfile, Proxy, Inject]);
    // On a booted device a shaper that won't load is refused before anything changes.
    assert_eq!(shape_steps("boot", true, true, false), [Preflight, WriteProfile, Proxy, Inject]);
    assert_eq!(shape_steps("launchd", true, true, false), [Preflight, WriteProfile, Proxy, Inject]);
    assert_eq!(shape_steps("launchd", false, true, false), [Preflight, WriteProfile, Inject]);
    // Without injection nothing is preflighted.
    assert_eq!(shape_steps("none", true, true, false), [WriteProfile, Proxy]);
    assert_eq!(shape_steps("none", false, false, false), [WriteProfile]);
    // Back online, the proxy no longer points at a closed port when apps are told.
    assert_eq!(shape_steps("launchd", true, true, true), [Preflight, Proxy, WriteProfile, Inject]);
    assert_eq!(shape_steps("none", false, true, true), [WriteProfile]);
}

#[test]
fn boot_many_settles_by_default_with_a_timeout_for_its_concurrency() {
    let none = || Err("unused".to_owned());
    let plan = boot_plan(&json!({}), 8, true, none).expect("boot_many");
    assert!(plan.settle.is_some(), "boot_many settles unless told not to");
    assert_eq!(plan.settle_timeout, Duration::from_secs(1200));
    assert!(boot_plan(&json!({"settle": false}), 8, true, none).expect("no settle").settle.is_none());
    let plan = boot_plan(&json!({"timeout_s": 120, "settle": true}), 1, false, none).expect("boot");
    assert_eq!((plan.timeout, plan.settle_timeout), (Duration::from_secs(120), Duration::from_secs(600)), "separate budgets");
    assert_eq!(
        boot_plan(&json!({"settle": true, "settle_timeout_s": 30}), 1, false, none).expect("given").settle_timeout,
        Duration::from_secs(30)
    );
    assert!(boot_plan(&json!({}), 1, false, none).expect("boot").settle.is_none(), "boot settles only when asked");
}

#[test]
fn a_profile_reports_what_launchctl_did() {
    let labels = ["com.apple.a", "com.apple.b", "com.apple.c", "com.apple.gone"];
    // As the iOS 27.2 runtime's launchctl prints them.
    let loaded = "PID\tStatus\tLabel\n12\t0\tcom.apple.a\n-\t0\tcom.apple.b\n13\t0\tcom.apple.c\n";
    let disabled = "\n\tdisabled services = {\n\t\t\"com.apple.a\" => disabled\n\t\t\"com.apple.b\" => enabled\n\
                    \t\t\"com.apple.gone\" => true\n\t\t\"com.apple.other\" => disabled\n\t}\n";
    // b: launchctl refused; c: it said nothing but launchd doesn't list it disabled; gone:
    // disabled (launchctl disables any label), but there was no such job loaded.
    assert_eq!(
        profile_outcome(&labels, loaded, &[], &["com.apple.b"], disabled, false),
        Applied {
            changed: 2,
            failed: vec!["com.apple.b".into(), "com.apple.c".into()],
            not_loaded: vec!["com.apple.gone".into()],
            already: 0,
            kept: vec![]
        }
    );
    // Undone: a label is enabled once launchd no longer lists it disabled.
    let undone = "\t\"com.apple.a\" => enabled\n\t\"com.apple.gone\" => disabled\n";
    let r = profile_outcome(&labels, "", &[], &[], undone, true);
    assert_eq!((r.changed, &r.failed), (3, &vec!["com.apple.gone".to_owned()]));
    assert_eq!(r.to_json(true), json!({"enabled": 3, "failed": ["com.apple.gone"], "kept": []}));
    // No listings from launchctl: judged by what it refused alone.
    let r = profile_outcome(&labels, "", &[], &["com.apple.c"], "", false);
    assert_eq!((r.changed, &r.failed, r.not_loaded.len()), (3, &vec!["com.apple.c".to_owned()], 0));
    assert_eq!(r.to_json(false), json!({"disabled": 3, "failed": ["com.apple.c"], "not_loaded": [], "already": 0}));
    // What the runtime's launchctl prints when disabling a running job: a warning, not a failure.
    assert!(!launchctl_refused(
        "Warning: Please switch to user/foreground/com.apple.translationd service identifier (rdar://78126471)\n"
    ));
    assert!(!launchctl_refused(""));
    assert!(launchctl_refused("Could not find service \"x\" in domain for system\n"));
}

#[test]
fn a_long_input_gets_a_wait_that_follows_its_own_duration() {
    let allow = |v: serde_json::Value| sim_api_engine::ios::input_allowance("tap", &v);
    assert_eq!(allow(serde_json::json!({"x": 1})), Duration::ZERO);
    assert_eq!(allow(serde_json::json!({"hold_ms": 600_000})), Duration::from_secs(600));
    // `clipboard_settle_ms` is waited after every paste run of `text`, not once (default 500).
    assert_eq!(allow(serde_json::json!({"duration_ms": 1000, "clipboard_settle_ms": 500})), Duration::from_millis(1000));
    assert_eq!(allow(serde_json::json!({"text": "é", "clipboard_settle_ms": 700})), Duration::from_millis(50 + 700));
    assert_eq!(allow(serde_json::json!({"text": "é a é", "clipboard_settle_ms": 700})), Duration::from_millis(5 * 50 + 2 * 700));
    assert_eq!(allow(serde_json::json!({"text": "é"})), Duration::from_millis(50 + 500));
    // Plain text too: under a keyboard that would change it, it is pasted (#4851).
    assert_eq!(allow(serde_json::json!({"text": "abcd"})), Duration::from_millis(200 + 500));
    assert_eq!(allow(serde_json::json!({"hold_ms": u64::MAX, "duration_ms": 5})), Duration::from_millis(u64::MAX));
    // A dtuhidd repair restarts backboardd and waits up to 30 s for SpringBoard (#1177).
    assert_eq!(allow(serde_json::json!({"repair": true})), Duration::from_secs(45));
    assert_eq!(sim_api_engine::ios::input_allowance("repair_input", &serde_json::json!({})), Duration::from_secs(45));
}

#[test]
fn a_reapplied_profile_touches_only_the_jobs_that_came_back() {
    let labels = ["com.apple.a", "com.apple.companionappd", "com.apple.NPKCompanionAgent", "com.apple.new"];
    // A slimmed device after a reboot (as slim-launchctl-list / print-disabled read on iOS
    // 27.2): a is still off; the companions came back enabled and running; new was never
    // disabled (added to the profile since) and isn't running.
    let loaded = "PID\tStatus\tLabel\n66382\t0\tcom.apple.companionappd\n66387\t0\tcom.apple.NPKCompanionAgent\n\
                  12\t0\tcom.apple.SpringBoard\n";
    let disabled = "\tdisabled services = {\n\t\t\"com.apple.a\" => disabled\n\
                    \t\t\"com.apple.companionappd\" => enabled\n\t\t\"com.apple.NPKCompanionAgent\" => disabled\n\t}\n";
    assert_eq!(
        still_on(&labels, loaded, disabled),
        ["com.apple.companionappd", "com.apple.NPKCompanionAgent", "com.apple.new"],
        "re-enabled, loaded though disabled, and never disabled"
    );
    // A fresh device (nothing disabled) or a listing that couldn't be read: every job.
    assert_eq!(still_on(&labels, loaded, "\tdisabled services = {\n\t}\n"), labels);
    assert_eq!(still_on(&labels, "", disabled), labels);
    assert_eq!(still_on(&labels, loaded, ""), labels);
    // What was left alone counts as disabled and isn't reported as not loaded.
    let after = "\t\"com.apple.a\" => disabled\n\t\"com.apple.companionappd\" => disabled\n\
                 \t\"com.apple.NPKCompanionAgent\" => disabled\n\t\"com.apple.new\" => disabled\n";
    let r = profile_outcome(&labels, loaded, &["com.apple.a"], &[], after, false);
    assert_eq!(r, Applied { changed: 4, failed: vec![], not_loaded: vec!["com.apple.new".into()], already: 1, kept: vec![] });
    assert_eq!(r.to_json(false)["already"], json!(1));
    assert_eq!(r.to_json(true).get("already"), None, "undo touches every job");
}

#[test]
fn the_slim_profile_keeps_sleepd() {
    // Without sleepd, SpringBoard and mobiletimerd spin retrying its mach service on every
    // later boot and the device never settles (docs/farm.md).
    let slim = profile("slim").expect("slim");
    assert!(!slim.disabled.contains(&"com.apple.sleepd"));
    assert_eq!(slim.disabled.len(), 93);
    for companion in ["com.apple.companionappd", "com.apple.NPKCompanionAgent", "com.apple.brook.brookcompaniond"] {
        assert!(slim.disabled.contains(&companion), "{companion} stays in: re-applied on every boot");
    }
}

#[test]
fn the_slim_profile_turns_off_what_a_fresh_clone_still_burns_cpu_on() {
    // Measured per launchd job in a slim clone's first 120 s (iOS 27.2 and 18.6, docs/farm.md):
    // linkd runs donotdisturbd's Focus-filter first-launch task, which starts the Calendar,
    // Safari and Messages App Intents extensions and Calendar itself 13-38 s after the boot,
    // the burst that held the settle window open; the rest are watch, account-sync, fitness
    // and Focus-status daemons with nothing to do on a test device.
    let slim = profile("slim").expect("slim");
    for label in [
        "com.apple.linkd",
        "com.apple.nanotimekitcompaniond",
        "com.apple.nanoprefsyncd.2",
        "com.apple.dataaccess.dataaccessd",
        "com.apple.Safari.passwordbreachd",
        "com.apple.activitysharingd",
        "com.apple.activityawardsd",
        "com.apple.fitcore",
        "com.apple.StatusKitAgent",
        "com.apple.avatarsd",
        "com.apple.modelcatalogd",
        "com.apple.familynotification",
    ] {
        assert!(slim.disabled.contains(&label), "{label}");
    }
    // Heavy too, but app flows reach them: notifications and Focus (push), Live Activities,
    // password AutoFill and passkeys, CallKit, EventKit, assets the keyboard and fonts load,
    // and the log stream `logs` reads.
    for kept in [
        "com.apple.donotdisturbd",
        "com.apple.liveactivitiesd",
        "com.apple.AuthenticationServicesCore.AuthenticationServicesAgent",
        "com.apple.telephonyutilities.callservicesd",
        "com.apple.calaccessd",
        "com.apple.mobileassetd",
        "com.apple.identityservicesd",
        "com.apple.diagnosticd",
    ] {
        assert!(!slim.disabled.contains(&kept), "{kept} is needed");
    }
}

#[test]
fn the_slim_profile_turns_off_what_reenables_the_watch_daemons() {
    // nanoregistrylaunchd enables the 17 NanoLaunchDaemons whenever it runs; without it off,
    // the companions come back one to three minutes after every boot (docs/farm.md).
    let slim = profile("slim").expect("slim");
    for label in
        ["com.apple.nanoregistrylaunchd", "com.apple.addressbooksyncd", "com.apple.bulletindistributord", "com.apple.pairedsyncd"]
    {
        assert!(slim.disabled.contains(&label), "{label}");
    }
    let unique: std::collections::HashSet<_> = slim.disabled.iter().collect();
    assert_eq!(unique.len(), slim.disabled.len(), "no label twice");
}

#[test]
fn a_preset_disables_the_profile_before_boot_and_keeps_other_overrides() {
    let dir = sim_core::scratch::Scratch::new("simee-preset");
    let path = dir.join("com.apple.CoreSimulator.SimDevice.X").join("disabled.plist");
    // A clone's first boot: no directory yet.
    assert_eq!(preset_disables(&path, "test", &["a", "b"]), Ok(2));
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(path.parent().expect("dir")).expect("made").permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "as launchd_sim makes it");
    }
    // A later boot: launchd (or nanoregistrylaunchd) enabled `b` and kept its own `c`.
    std::fs::write(&path, sim_core::launchd::render(&[("b".into(), false), ("c".into(), false)], &["a"], true)).expect("write");
    assert_eq!(preset_disables(&path, "test", &["a", "b"]), Ok(1), "only b is new");
    let back = sim_core::launchd::parse(&std::fs::read_to_string(&path).expect("read")).expect("parse");
    assert_eq!(back, [("b".to_owned(), true), ("c".to_owned(), false), ("a".to_owned(), true)]);
    assert_eq!(preset_disables(&path, "test", &["a", "b"]), Ok(0), "nothing to write");
    // A file simee can't read is left alone.
    std::fs::write(&path, "bplist00").expect("write");
    assert!(preset_disables(&path, "test", &["a"]).is_err());
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "bplist00");
}

#[test]
fn create_with_the_automobile_profile_writes_automobiles_three_disables_before_any_boot() {
    let automobile = profile("automobile").expect("automobile");
    assert_eq!(automobile.disabled, ["com.apple.PosterBoard", "com.apple.chronod", "com.apple.liveactivitiesd"]);
    // slim is unchanged by it: Live Activities stay on there.
    assert!(!profile("slim").expect("slim").disabled.contains(&"com.apple.liveactivitiesd"));
    let dir = sim_core::scratch::Scratch::new("simee-created");
    let path = dir.join("com.apple.CoreSimulator.SimDevice.Y").join("disabled.plist");
    let made = created_profile_at(&path, "com.apple.CoreSimulator.SimRuntime.iOS-27-2", automobile);
    assert_eq!(made["preset"], 3);
    assert_eq!(made["path"], path.display().to_string());
    assert_eq!(made["applied"], true, "{made}");
    assert!(made["reason"].as_str().is_some(), "{made}");
    let back = sim_core::launchd::parse(&std::fs::read_to_string(&path).expect("read")).expect("parse");
    assert!(sim_core::launchd::all_disabled(&back, automobile.disabled));
    // Again (a re-provision): nothing new.
    assert_eq!(created_profile_at(&path, "com.apple.CoreSimulator.SimRuntime.iOS-27-2", automobile)["preset"], 0);
    // A file simee can't read: the device stays made, and the answer says why.
    std::fs::write(&path, "bplist00").expect("write");
    let failed = created_profile_at(&path, "com.apple.CoreSimulator.SimRuntime.iOS-27-2", automobile);
    assert_eq!(failed["name"], "automobile");
    assert!(failed["preset_error"].as_str().is_some_and(|e| e.contains("isn't a property list")), "{failed}");
    assert_eq!(failed["applied"], false, "{failed}");
    assert!(failed["reason"].as_str().is_some_and(|e| e.contains("isn't a property list")), "{failed}");
}

#[test]
fn the_temp_file_for_the_disables_is_never_a_planted_symlink() {
    let dir = sim_core::scratch::Scratch::new("simee-write-new");
    std::fs::create_dir_all(&dir).expect("dir");
    let victim = dir.join("victim");
    std::fs::write(&victim, "keep").expect("victim");
    let tmp = dir.join("disabled.plist.simee");
    std::os::unix::fs::symlink(&victim, &tmp).expect("plant");
    assert!(write_new(&tmp, &dir, b"x").is_err(), "an existing name, symlink or not, is refused");
    assert_eq!(std::fs::read_to_string(&victim).expect("read"), "keep", "not written through the link");
    // A dangling link too (O_EXCL fails on the link itself).
    std::fs::remove_file(&tmp).expect("rm");
    std::os::unix::fs::symlink(dir.join("missing"), &tmp).expect("plant dangling");
    assert!(write_new(&tmp, &dir, b"x").is_err());
    assert!(!dir.join("missing").exists());
    std::fs::remove_file(&tmp).expect("rm");
    // A free name works and has the bytes.
    write_new(&tmp, &dir, b"ok").expect("free name");
    assert_eq!(std::fs::read_to_string(&tmp).expect("read"), "ok");
    // A directory that is itself a symlink is refused, and leaves no file behind.
    let link_dir = sim_core::scratch::Scratch::new("simee-write-new-link");
    let link = link_dir.join("link");
    std::os::unix::fs::symlink(&dir, &link).expect("dir link");
    let via = link.join("new");
    assert!(write_new(&via, &link, b"x").is_err());
    assert!(!dir.join("new").exists());
}

#[test]
fn the_disables_are_not_written_into_another_users_directory() {
    // The sticky, world-writable /private/tmp (macOS) or /tmp is root's: anyone can create a
    // file in it, which is what a hostile directory looks like. Skipped as root (the owner).
    let dir = std::path::Path::new(if std::path::Path::new("/private/tmp").is_dir() { "/private/tmp" } else { "/tmp" });
    let tmp = dir.join(format!("simee-foreign-dir-{}", std::process::id()));
    match write_new(&tmp, dir, b"x") {
        Err(e) => {
            assert!(e.contains("isn't a directory owned by the current user"), "{e}");
            assert!(!tmp.exists(), "nothing left behind");
        }
        Ok(()) => {
            eprintln!("skipped: running as the directory's owner (root), no other uid to test with");
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// The two overrides directories of one device under a scratch root: (`/private/var/tmp`'s
/// file, `/private/tmp`'s file).
fn overrides_dirs(name: &str) -> (sim_core::scratch::Scratch, std::path::PathBuf, std::path::PathBuf) {
    let root = sim_core::scratch::Scratch::new(&format!("simee-{name}"));
    let var = root.join("var").join("disabled.plist");
    let tmp = root.join("tmp").join("disabled.plist");
    for f in [&var, &tmp] {
        std::fs::create_dir_all(f.parent().expect("dir")).expect("dir");
    }
    (root, var, tmp)
}

/// launchd_sim's log beside `plist`, last written `at`.
fn launchd_log(plist: &Path, at: std::time::SystemTime) {
    let f = std::fs::File::create(plist.with_file_name("launchd.log")).expect("log");
    f.set_modified(at).expect("mtime");
}

#[test]
fn a_boot_whose_launchd_read_every_disable_is_held_without_a_spawn() {
    let (root, var, tmp) = overrides_dirs("held");
    let labels = ["com.apple.a", "com.apple.b"];
    let started = std::time::SystemTime::now() - Duration::from_secs(2);
    let earlier = started - Duration::from_secs(60);
    let file = |entries: &[(&str, bool)]| {
        sim_core::launchd::render(&entries.iter().map(|(l, d)| ((*l).to_owned(), *d)).collect::<Vec<_>>(), &[], true)
    };
    // A runtime that logs in neither directory: the spawns, as before.
    std::fs::write(&var, file(&[("com.apple.a", true), ("com.apple.b", true)])).expect("write");
    assert_eq!(preset_held_in(&var, &tmp, &labels, started), None, "no log: can't tell which file launchd read");
    launchd_log(&var, earlier);
    assert_eq!(preset_held_in(&var, &tmp, &labels, started), None, "only an earlier boot's log");
    // iOS 18.6-27.2: launchd logged beside the preset this boot.
    launchd_log(&var, std::time::SystemTime::now());
    assert_eq!(preset_held_in(&var, &tmp, &labels, started), Some(2), "all disabled");
    std::fs::write(&var, file(&[("com.apple.a", true), ("com.apple.b", false), ("com.apple.c", true)])).expect("write");
    assert_eq!(preset_held_in(&var, &tmp, &labels, started), None, "some: b enabled (nanoregistrylaunchd)");
    std::fs::write(&var, file(&[("com.apple.a", false)])).expect("write");
    assert_eq!(preset_held_in(&var, &tmp, &labels, started), None, "none");
    std::fs::write(&var, "bplist00").expect("write");
    assert_eq!(preset_held_in(&var, &tmp, &labels, started), None, "a file simee can't read");
    std::fs::remove_file(&var).expect("rm");
    assert_eq!(preset_held_in(&var, &tmp, &labels, started), None, "missing");
    // iOS 18.0: launchd read the boot option's file; an all-disabled preset beside an earlier
    // log is the file it ignored.
    std::fs::write(&var, file(&[("com.apple.a", true), ("com.apple.b", true)])).expect("write");
    launchd_log(&var, earlier);
    assert_eq!(preset_held_in(&var, &tmp, &labels, started), None, "no log this boot, and no option file");
    launchd_log(&tmp, std::time::SystemTime::now());
    assert_eq!(preset_held_in(&var, &tmp, &labels, started), None, "the option's file is missing");
    std::fs::write(&tmp, file(&[("com.apple.b", true), ("com.apple.a", true), ("com.apple.nano", false)])).expect("write");
    assert_eq!(preset_held_in(&var, &tmp, &labels, started), Some(2));
    // Both logged this boot: neither file is trusted.
    launchd_log(&var, std::time::SystemTime::now());
    assert_eq!(preset_held_in(&var, &tmp, &labels, started), None);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_boot_option_keeps_the_last_boots_overrides_and_disables_the_profile() {
    let (root, _, tmp) = overrides_dirs("boot-jobs");
    // A clone: no file.
    assert_eq!(boot_jobs_from(&tmp, &["a", "b"]), [("a".to_owned(), true), ("b".to_owned(), true)]);
    // An iOS 18.0 reboot: the file launchd wrote, with an `enable` of its own and of a profile label.
    std::fs::write(&tmp, sim_core::launchd::render(&[("nano".into(), false), ("b".into(), false)], &["a"], true)).expect("write");
    assert_eq!(boot_jobs_from(&tmp, &["a", "b"]), [("nano".to_owned(), false), ("b".to_owned(), true), ("a".to_owned(), true)]);
    // Unreadable: the profile alone.
    std::fs::write(&tmp, "bplist00").expect("write");
    assert_eq!(boot_jobs_from(&tmp, &["a"]), [("a".to_owned(), true)]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_disabled_job_launchd_loads_anyway_is_left_alone_unless_it_runs() {
    // launchd_sim loads siri.context.service though it's disabled and re-creates it 0.25 s
    // after a bootout (iOS 27.2): stopping it again is two spawns for nothing.
    let labels = ["com.apple.siri.context.service", "com.apple.a"];
    let disabled = "\t\"com.apple.siri.context.service\" => disabled\n\t\"com.apple.a\" => disabled\n";
    let idle = "PID\tStatus\tLabel\n-\t0\tcom.apple.siri.context.service\n-\t0\tcom.apple.a\n12\t0\tcom.apple.SpringBoard\n";
    assert_eq!(still_on(&labels, idle, disabled), ["com.apple.a"], "another loaded job is still stopped");
    let running = "PID\tStatus\tLabel\n77\t0\tcom.apple.siri.context.service\n12\t0\tcom.apple.SpringBoard\n";
    assert_eq!(still_on(&labels, running, disabled), ["com.apple.siri.context.service"], "running: stopped");
    let enabled = "\t\"com.apple.siri.context.service\" => enabled\n\t\"com.apple.a\" => disabled\n";
    assert_eq!(still_on(&labels, idle, enabled), labels, "not disabled yet: disabled");
    let r = profile_outcome(&labels, idle, &["com.apple.siri.context.service"], &[], disabled, false);
    assert_eq!(r, Applied { changed: 2, failed: vec![], not_loaded: vec![], already: 1, kept: vec![] });
}

/// `boot {profile: "slim"}` as it was when the profile became a table (#199): the same 74
/// labels in the same order, then the six the 2026-12-04 research added and the four #2735's footprint ranking added and the three its cut column added, each written disabled before the boot. A change to the profile
/// changes this pin on purpose, with its evidence in the table.
const SLIM_AT_199: &str = "com.apple.PosterBoard com.apple.chronod com.apple.assistant_cdmd \
    com.apple.siriactionsd com.apple.siriinferenced com.apple.siriknowledged com.apple.sirittsd com.apple.siri.context.service \
    com.apple.corespeechd com.apple.voicebankingd com.apple.suggestd com.apple.textunderstandingd com.apple.generativeexperiencesd \
    com.apple.spotlightknowledged.updater com.apple.parsecd com.apple.photoanalysisd com.apple.mediaanalysisd com.apple.healthd \
    com.apple.homed com.apple.homeeventsd com.apple.fitnesscoachingd com.apple.fitnessintelligenced com.apple.appstored \
    com.apple.itunesstored com.apple.itunescloudd com.apple.amsengagementd com.apple.ap.adprivacyd com.apple.ap.promotedcontentd \
    com.apple.cloudd com.apple.email.maild com.apple.icloudmailagent com.apple.newsd com.apple.weatherd com.apple.passd \
    com.apple.financed com.apple.gamed com.apple.SafariBookmarksSyncAgent com.apple.followupd com.apple.remindd com.apple.routined \
    com.apple.geoanalyticsd com.apple.navd com.apple.peopled com.apple.sociallayerd com.apple.ScreenTimeAgent \
    com.apple.UsageTrackingAgent com.apple.FamilyControlsAgent com.apple.nanoregistrylaunchd com.apple.addressbooksyncd \
    com.apple.bulletindistributord com.apple.pairedsyncd com.apple.NPKCompanionAgent com.apple.companionappd com.apple.wcd \
    com.apple.brook.brookcompaniond com.apple.findmy.findmylocated com.apple.triald com.apple.mlhostd com.apple.jetpackassetd \
    com.apple.replicatord com.apple.diagnosticextensionsd com.apple.linkd com.apple.nanotimekitcompaniond com.apple.nanoprefsyncd.2 \
    com.apple.dataaccess.dataaccessd com.apple.Safari.passwordbreachd com.apple.activitysharingd com.apple.activityawardsd \
    com.apple.fitcore com.apple.StatusKitAgent com.apple.avatarsd com.apple.modelcatalogd com.apple.familynotification \
    com.apple.remotemanagementd com.apple.AppSSODaemon com.apple.GSSCred com.apple.finhealthd com.apple.healthcontentd \
    com.apple.ScreenTimeSettingsAgent com.apple.searchd com.apple.fileindexerd com.apple.accessibility.axassetsd \
    com.apple.amsaccountsd com.apple.mediaremoted com.apple.mobiletimerd com.apple.biomed com.apple.intelligencetasksd \
    com.apple.askpermissiond com.apple.ind com.apple.cdpd com.apple.appleaccountd com.apple.featureaccessd \
    com.apple.ManagedSettingsAgent";

#[test]
fn boot_with_the_slim_profile_is_unchanged() {
    let none = || -> Result<Shapers, String> { Err("unused".into()) };
    let plan = boot_plan(&json!({"profile": "slim"}), 1, false, none).expect("boot");
    let slim = plan.profile.expect("a profile");
    assert_eq!((slim.name, slim.disabled.join(" ")), ("slim", SLIM_AT_199.to_owned()));
    // What the boot of a shut-down device hands CoreSimulator (no earlier overrides): each disabled.
    let dir = sim_core::scratch::Scratch::new("simee-no-such");
    let missing = dir.join("no-such/disabled.plist");
    let jobs = boot_jobs_from(&missing, slim.disabled);
    assert_eq!(jobs.len(), 93);
    assert!(jobs.iter().zip(SLIM_AT_199.split(' ')).all(|((label, off), want)| label == want && *off));
    assert!(boot_plan(&json!({}), 1, false, none).expect("boot").profile.is_none(), "no profile unless named");
    assert_eq!(
        boot_plan(&json!({"profile": "lean"}), 1, false, none).expect_err("unknown"),
        "unknown profile `lean` (slim, slim-wallpaper, automobile)"
    );
    // #2736: the wallpaper's profile is slim's with PosterBoard on, and the only one that stops the gallery's extensions.
    let wallpaper = boot_plan(&json!({"profile": "slim-wallpaper"}), 1, false, none).expect("boot").profile.expect("a profile");
    assert_eq!(wallpaper.disabled, &slim.disabled[1..]);
    assert_eq!(PROFILES.iter().filter(|p| p.stops_posters).map(|p| p.name).collect::<Vec<_>>(), ["slim-wallpaper"]);
    // #871: AutoMobile's defaults are their own profile, booted the same way.
    let automobile = boot_plan(&json!({"profile": "automobile"}), 1, false, none).expect("boot").profile.expect("a profile");
    assert_eq!(automobile.name, "automobile");
    assert!(boot_jobs_from(&missing, automobile.disabled).iter().all(|(_, off)| *off));
}

#[test]
fn the_table_drives_the_slim_profile() {
    let slim = profile("slim").expect("slim");
    let table: Vec<&str> = sim_trace::launchd_profiles::SLIM.iter().map(|j| j.label).collect();
    assert_eq!(slim.disabled, table, "the table's labels, in its order");
    // Every job a simee method reaches is on the keep list the table is checked against.
    for (method, jobs) in NEEDED_BY_METHODS {
        for job in *jobs {
            assert!(sim_trace::launchd_profiles::KEPT.iter().any(|k| k.label == *job), "`{method}` needs {job}: kept");
        }
    }
}

/// A device's launchctl as far as a profile uses it: `list`, `print-disabled system`,
/// `disable`/`enable`/`bootout system/<label>`, with every call recorded.
struct FakeLaunchctl {
    /// Loaded jobs: label → PID (None: loaded, not running).
    loaded: std::collections::BTreeMap<String, Option<i32>>,
    disabled: std::collections::BTreeMap<String, bool>,
    refuse: Vec<String>,
    calls: Vec<String>,
    /// The size of each batch run at once ([`Launchctl::run_all`]).
    batches: Vec<usize>,
}

impl Launchctl for FakeLaunchctl {
    fn run(&mut self, args: &[&str]) -> Result<sim_coresim::ExecOutput, String> {
        FakeLaunchctl::run(self, args)
    }

    fn run_all(&mut self, calls: &[Vec<&str>]) -> Vec<Result<sim_coresim::ExecOutput, String>> {
        self.batches.push(calls.len());
        calls.iter().map(|args| FakeLaunchctl::run(self, args)).collect()
    }
}

impl FakeLaunchctl {
    fn new(loaded: &[&str]) -> Self {
        let loaded = loaded.iter().enumerate().map(|(i, l)| ((*l).to_owned(), Some(100 + i as i32))).collect();
        Self { loaded, disabled: Default::default(), refuse: Vec::new(), calls: Vec::new(), batches: Vec::new() }
    }

    fn run(&mut self, args: &[&str]) -> Result<sim_coresim::ExecOutput, String> {
        self.calls.push(args.join(" "));
        let out = |stdout: String, stderr: &str| {
            Ok(sim_coresim::ExecOutput { pid: 1, stdout, stderr: stderr.to_owned(), ..Default::default() })
        };
        let label = args.get(1).and_then(|t| t.strip_prefix("system/")).unwrap_or_default().to_owned();
        match args[0] {
            "list" => {
                let rows: String =
                    self.loaded.iter().map(|(l, pid)| format!("{}\t0\t{l}\n", pid.map_or("-".to_owned(), |p| p.to_string()))).collect();
                out(format!("PID\tStatus\tLabel\n{rows}"), "")
            }
            "print-disabled" => {
                let rows: String = self
                    .disabled
                    .iter()
                    .map(|(l, off)| format!("\t\t\"{l}\" => {}\n", if *off { "disabled" } else { "enabled" }))
                    .collect();
                out(format!("\tdisabled services = {{\n{rows}\t}}\n"), "")
            }
            _ if self.refuse.contains(&label) => out(String::new(), "Could not find service in domain for system\n"),
            "disable" | "enable" => {
                self.disabled.insert(label, args[0] == "disable");
                out(String::new(), "")
            }
            "bootout" => {
                self.loaded.remove(&label);
                out(String::new(), "Boot-out failed: 5: Input/output error\n")
            }
            other => Err(format!("the fake launchctl has no `{other}`")),
        }
    }

    fn count(&self, verb: &str) -> usize {
        self.calls.iter().filter(|c| c.starts_with(&format!("{verb} "))).count()
    }
}

#[test]
fn a_profile_applies_and_undoes_the_tables_jobs_through_launchctl() {
    let slim = profile("slim").expect("slim");
    // A fresh clone: every job of the table loaded and running, plus SpringBoard.
    let mut loaded = slim.disabled.to_vec();
    loaded.push("com.apple.SpringBoard");
    let mut lc = FakeLaunchctl::new(&loaded);
    let r = apply_jobs(slim.disabled, false, &mut lc).expect("applied").0;
    assert_eq!(r, Applied { changed: 93, failed: vec![], not_loaded: vec![], already: 0, kept: vec![] });
    assert_eq!((lc.count("disable"), lc.count("bootout"), lc.count("enable")), (93, 93, 0));
    assert!(lc.disabled.values().all(|off| *off) && lc.disabled.len() == 93);
    assert_eq!(lc.loaded.keys().collect::<Vec<_>>(), ["com.apple.SpringBoard"], "only the table's jobs were stopped");

    // Applied again on a later boot where nothing came back: two reads, no spawn per job.
    lc.calls.clear();
    let r = apply_jobs(slim.disabled, false, &mut lc).expect("again").0;
    assert_eq!((r.changed, r.already, r.failed.len()), (93, 93, 0));
    assert_eq!(lc.calls, ["list", "print-disabled system"]);

    // Undo enables each of the table's jobs (they run from the next boot) and stops none.
    lc.calls.clear();
    let r = apply_jobs(slim.disabled, true, &mut lc).expect("undone").0;
    assert_eq!(r.to_json(true), json!({"enabled": 93, "failed": [], "kept": []}));
    assert_eq!((lc.count("enable"), lc.count("disable"), lc.count("bootout")), (93, 0, 0));
    assert!(lc.disabled.values().all(|off| !*off));

    // A job launchctl refuses is reported, the rest still applied.
    let mut lc = FakeLaunchctl::new(&loaded);
    lc.refuse.push("com.apple.linkd".to_owned());
    let r = apply_jobs(slim.disabled, false, &mut lc).expect("applied").0;
    assert_eq!((r.changed, r.failed), (92, vec!["com.apple.linkd".to_owned()]));
}

#[test]
fn a_profiles_changes_run_eight_at_a_time_each_batch_disabled_before_it_is_stopped() {
    let slim = profile("slim").expect("slim");
    let n = slim.disabled.len();
    let mut lc = FakeLaunchctl::new(slim.disabled);
    apply_jobs(slim.disabled, false, &mut lc).expect("applied");
    // 93 labels: 12 batches of disables and 12 of bootouts, never more than 8 at once.
    assert_eq!(lc.batches.iter().sum::<usize>(), 2 * n);
    assert!(lc.batches.iter().all(|b| (1..=LAUNCHCTL_POOL).contains(b)), "{:?}", lc.batches);
    assert_eq!(lc.batches.len(), 2 * n.div_ceil(LAUNCHCTL_POOL));
    // The reads stay single, and each batch's disables come before its bootouts.
    assert_eq!(&lc.calls[..2], ["list", "print-disabled system"]);
    let verbs: Vec<&str> = lc.calls[2..lc.calls.len() - 1].iter().map(|c| c.split(' ').next().unwrap_or_default()).collect();
    for (i, chunk) in verbs.chunks(2 * LAUNCHCTL_POOL).enumerate() {
        let k = chunk.len() / 2;
        assert!(chunk[..k].iter().all(|v| *v == "disable") && chunk[k..].iter().all(|v| *v == "bootout"), "batch {i}: {chunk:?}");
    }
    assert_eq!(lc.calls.last().map(String::as_str), Some("print-disabled system"));

    // Undo enables in batches too, and stops nothing.
    lc.batches.clear();
    apply_jobs(slim.disabled, true, &mut lc).expect("undone");
    assert_eq!(lc.batches.len(), n.div_ceil(LAUNCHCTL_POOL));
    assert!(lc.batches.iter().all(|b| (1..=LAUNCHCTL_POOL).contains(b)));
}

/// A scratch overrides file `disabled.plist` in a directory of its own (removed first).
fn scratch_overrides(name: &str) -> (sim_core::scratch::Scratch, std::path::PathBuf) {
    let dir = sim_core::scratch::Scratch::new(&format!("simee-{name}"));
    let path = dir.join("com.apple.CoreSimulator.SimDevice.Z").join("disabled.plist");
    (dir, path)
}

fn overrides(path: &Path) -> Vec<(String, bool)> {
    read_overrides(path).expect("readable")
}

#[test]
fn create_on_ios_18_0_reports_the_preset_unapplied_and_writes_nothing() {
    let automobile = profile("automobile").expect("automobile");
    let (dir, path) = scratch_overrides("created-18-0");
    let made = created_profile_at(&path, "com.apple.CoreSimulator.SimRuntime.iOS-18-0", automobile);
    assert_eq!(made["name"], "automobile");
    assert_eq!(made["applied"], false, "{made}");
    assert!(made.get("preset").is_none(), "{made}");
    assert!(made["reason"].as_str().is_some_and(|r| r.contains("iOS 18.0") && r.contains("boot")), "{made}");
    assert!(!path.exists(), "nothing written that launchd won't read");
    // iOS 26: written, as before.
    let made = created_profile_at(&path, "com.apple.CoreSimulator.SimRuntime.iOS-26-2", automobile);
    assert_eq!(made["preset"], 3, "{made}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn create_on_an_unmeasured_runtime_writes_the_preset_and_says_it_is_unverified() {
    let automobile = profile("automobile").expect("automobile");
    for runtime in ["iOS-18-2", "iOS-17-5", "tvOS-18-0", "watchOS-11-0", "xrOS-2-0"] {
        let (dir, path) = scratch_overrides(&format!("created-{runtime}"));
        let made = created_profile_at(&path, &format!("com.apple.CoreSimulator.SimRuntime.{runtime}"), automobile);
        assert!(made["applied"].is_null() && made.get("applied").is_some(), "{runtime}: {made}");
        assert_eq!(made["preset"], 3, "{runtime}: {made}");
        assert!(made["reason"].as_str().is_some_and(|r| r.contains("measured") && r.contains("boot")), "{runtime}: {made}");
        assert!(path.exists(), "{runtime}: still written");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn two_concurrent_applies_keep_both_applied_entries() {
    let (slim, automobile) = (profile("slim").expect("slim"), profile("automobile").expect("automobile"));
    for round in 0..20 {
        let (dir, path) = scratch_overrides(&format!("concurrent-{round}"));
        let gate = std::sync::Barrier::new(2);
        std::thread::scope(|s| {
            for p in [slim, automobile] {
                let (path, gate) = (&path, &gate);
                s.spawn(move || {
                    gate.wait();
                    preset_disables(path, p.name, p.disabled).expect("applied");
                });
            }
        });
        let ledger = read_ledger(&path.with_file_name(sim_core::launchd::LEDGER_FILE)).expect("ledger");
        let mut applied = ledger.applied.clone();
        applied.sort();
        assert_eq!(applied, ["automobile", "slim"], "round {round}");
        let all = overrides(&path);
        assert!(sim_core::launchd::all_disabled(&all, slim.disabled) && sim_core::launchd::all_disabled(&all, automobile.disabled));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_shut_down_undo_counts_only_what_it_changed() {
    let automobile = profile("automobile").expect("automobile");
    let (dir, path) = scratch_overrides("undo-count");
    // A device that never had a profile: nothing to change.
    let undone = undo_preset_at(&path, &dir.join("boot.plist"), automobile).expect("undone");
    assert_eq!(undone["enabled"], 0, "{undone}");
    assert!(!path.exists(), "nothing written");
    // One label disabled by hand and recorded as applied, the rest never were.
    std::fs::write(&path, sim_core::launchd::render_entries(&[("com.apple.chronod".to_owned(), true)])).expect("write");
    let undone = undo_preset_at(&path, &dir.join("boot.plist"), automobile).expect("undone");
    assert_eq!(undone["enabled"], 1, "{undone}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_failed_print_disabled_read_records_unknown_priors_that_undo_leaves_alone() {
    let automobile = profile("automobile").expect("automobile");
    let (dir, path) = scratch_overrides("unread");
    let ledger = path.with_file_name(sim_core::launchd::LEDGER_FILE);
    std::fs::create_dir_all(ledger.parent().expect("dir")).expect("dir");
    // The owner had disabled chronod; the first read of what's disabled fails.
    let mut lc = FakeLaunchctl::new(&[]);
    lc.disabled.insert("com.apple.chronod".to_owned(), true);
    let mut failed_once = false;
    apply_recorded(&ledger, automobile, false, &mut |a: &[&str]| {
        if a[0] == "print-disabled" && !std::mem::replace(&mut failed_once, true) {
            return Err("spawn failed".to_owned());
        }
        lc.run(a)
    })
    .expect("applied");
    let record = read_ledger(&ledger).expect("ledger");
    assert_eq!(record.applied, ["automobile"]);
    assert!(record.prior.iter().all(|(_, p)| *p == sim_core::launchd::Prior::Unknown), "{:?}", record.prior);
    // A later apply with a good read doesn't turn them into guesses.
    apply_recorded(&ledger, automobile, false, &mut lc).expect("again");
    assert!(read_ledger(&ledger).expect("ledger").prior.iter().all(|(_, p)| *p == sim_core::launchd::Prior::Unknown));
    let r = apply_recorded(&ledger, automobile, true, &mut lc).expect("undone");
    assert_eq!(r.to_json(true)["enabled"], 0, "nothing was read, so nothing is enabled");
    assert_eq!(r.kept.len(), 3, "all three are left as they are");
    assert_eq!(lc.disabled.get("com.apple.chronod"), Some(&true));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undoing_automobile_before_any_boot_restores_the_plist_from_before_it() {
    let automobile = profile("automobile").expect("automobile");
    let (dir, path) = scratch_overrides("undo-preset");
    std::fs::create_dir_all(path.parent().expect("dir")).expect("dir");
    // What was there before: an owner's override for chronod (enabled) and one of their own.
    let before = vec![("com.apple.chronod".to_owned(), false), ("com.apple.mine".to_owned(), true)];
    std::fs::write(&path, sim_core::launchd::render_entries(&before)).expect("write");
    assert_eq!(created_profile_at(&path, "com.apple.CoreSimulator.SimRuntime.iOS-26-2", automobile)["preset"], 3);
    let undone = undo_preset_at(&path, &dir.join("boot.plist"), automobile).expect("undone");
    assert_eq!(undone["enabled"], 3, "{undone}");
    assert_eq!(overrides(&path), before, "the plist is the one from before the preset");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_undo_clears_the_file_ios_18_0_boots_from_too() {
    let (slim, automobile) = (profile("slim").expect("slim"), profile("automobile").expect("automobile"));
    let (dir, path) = scratch_overrides("undo-boot-file");
    let boot = dir.join("boot").join("disabled.plist");
    preset_disables(&path, slim.name, slim.disabled).expect("slim");
    std::fs::create_dir_all(boot.parent().expect("dir")).expect("dir");
    let mut left = boot_jobs_from(&boot, slim.disabled);
    left.push(("com.apple.mine".to_owned(), true));
    std::fs::write(&boot, sim_core::launchd::render_entries(&left)).expect("write");
    let undone = undo_preset_at(&path, &boot, slim).expect("undone");
    assert_eq!(undone["enabled"], slim.disabled.len());
    // The next boot with another profile starts from that file: only the owner's own job is left in it.
    let next = boot_jobs_from(&boot, automobile.disabled);
    assert_eq!(next.len(), 1 + automobile.disabled.len(), "{next:?}");
    assert!(next.contains(&("com.apple.mine".to_owned(), true)));
    // One that can't be read is an error, and the ledger still has the profile.
    preset_disables(&path, slim.name, slim.disabled).expect("slim");
    std::fs::write(&boot, "bad").expect("write");
    assert!(undo_preset_at(&path, &boot, slim).is_err());
    let ledger = path.with_file_name(sim_core::launchd::LEDGER_FILE);
    assert_eq!(read_ledger(&ledger).expect("ledger").applied, ["slim"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_read_names_the_profiles_the_ledger_has_and_whether_launchd_holds_them() {
    let slim = profile("slim").expect("slim");
    let (dir, path) = scratch_overrides("profiles-on");
    let (ledger, boot) = (path.with_file_name(sim_core::launchd::LEDGER_FILE), dir.join("boot.plist"));
    assert_eq!(profiles_on_at(&ledger, Some(&path)), Ok(json!({})));
    preset_disables(&path, slim.name, slim.disabled).expect("slim");
    preset_disables(&path, "widgets", &["com.apple.chronod"]).expect("a resource's entry");
    assert_eq!(profiles_on_at(&ledger, Some(&path)), Ok(json!({"slim": true})));
    // iOS 18.0 after a plain boot, which deletes the file it reads; and a runtime nobody measured.
    assert_eq!(profiles_on_at(&ledger, Some(&boot)), Ok(json!({"slim": false})));
    assert_eq!(profiles_on_at(&ledger, None), Ok(json!({"slim": null})));
    std::fs::write(&path, "bad").expect("write");
    assert!(profiles_on_at(&ledger, Some(&path)).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undoing_automobile_keeps_what_slim_still_disables() {
    let (slim, automobile) = (profile("slim").expect("slim"), profile("automobile").expect("automobile"));
    // Preset before a boot: slim, then automobile.
    let (dir, path) = scratch_overrides("undo-layered");
    preset_disables(&path, slim.name, slim.disabled).expect("slim");
    preset_disables(&path, automobile.name, automobile.disabled).expect("automobile");
    let undone = undo_preset_at(&path, &dir.join("boot.plist"), automobile).expect("undone");
    assert_eq!(undone["kept"], json!(["com.apple.PosterBoard", "com.apple.chronod"]), "{undone}");
    let after = overrides(&path);
    assert!(sim_core::launchd::all_disabled(&after, slim.disabled), "slim's jobs stay off");
    assert!(!after.iter().any(|(l, _)| l == "com.apple.liveactivitiesd"), "automobile's own job is back to no override");

    // On a booted device, through launchctl, in the other order.
    let ledger = dir.join("booted").join(sim_core::launchd::LEDGER_FILE);
    std::fs::create_dir_all(ledger.parent().expect("dir")).expect("dir");
    let mut lc = FakeLaunchctl::new(&[]);
    apply_recorded(&ledger, automobile, false, &mut lc).expect("automobile");
    apply_recorded(&ledger, slim, false, &mut lc).expect("slim");
    lc.calls.clear();
    let r = apply_recorded(&ledger, automobile, true, &mut lc).expect("undone");
    assert_eq!(r.to_json(true), json!({"enabled": 1, "failed": [], "kept": ["com.apple.PosterBoard", "com.apple.chronod"]}));
    assert_eq!(lc.calls, ["enable system/com.apple.liveactivitiesd", "print-disabled system"]);
    assert_eq!(lc.disabled.get("com.apple.PosterBoard"), Some(&true), "slim still holds PosterBoard");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_non_string_profile_is_refused_on_create_and_boot() {
    let none = || -> Result<Shapers, String> { Err("unused".into()) };
    for bad in [json!({"profile": 3}), json!({"profile": true}), json!({"profile": ["slim"]})] {
        let e = boot_plan(&bad, 1, false, none).expect_err("refused");
        assert!(e.contains("`profile` must be a string"), "{e}");
        assert!(profile_param(&bad).is_err(), "{bad}");
    }
    assert_eq!(profile_param(&json!({})).expect("absent").map(|p| p.name), None);
    assert_eq!(profile_param(&json!({"profile": null})).expect("null").map(|p| p.name), None);
    assert_eq!(profile_param(&json!({"profile": "slim"})).expect("slim").map(|p| p.name), Some("slim"));
}

#[test]
fn automobiles_binary_plist_is_read_and_its_overrides_kept() {
    use crate::prefs::plist::{Plist, encode};
    let automobile = profile("automobile").expect("automobile");
    let (dir, path) = scratch_overrides("binary");
    std::fs::create_dir_all(path.parent().expect("dir")).expect("dir");
    // As AutoMobile writes it after `simctl create`: PosterBoard off, binary.
    let bin =
        encode(&Plist::Dict(vec![("com.apple.PosterBoard".into(), Plist::Bool(true)), ("com.apple.x".into(), Plist::Bool(false))]))
            .expect("encode");
    std::fs::write(&path, &bin).expect("write");
    assert_eq!(overrides(&path), [("com.apple.PosterBoard".to_owned(), true), ("com.apple.x".to_owned(), false)]);
    assert_eq!(preset_disables(&path, automobile.name, automobile.disabled), Ok(2), "PosterBoard was off already");
    let after = overrides(&path);
    assert!(sim_core::launchd::all_disabled(&after, automobile.disabled));
    assert!(after.contains(&("com.apple.x".to_owned(), false)), "AutoMobile's other overrides kept");
    // The boot option's file and a held check read it too.
    std::fs::write(&path, &bin).expect("write");
    assert_eq!(boot_jobs_from(&path, &["com.apple.chronod"])[0], ("com.apple.PosterBoard".to_owned(), true));
    // A binary plist that isn't a dictionary of booleans is still refused, and left alone.
    let other = encode(&Plist::Dict(vec![("a".into(), Plist::String("x".into()))])).expect("encode");
    std::fs::write(&path, &other).expect("write");
    assert!(preset_disables(&path, automobile.name, automobile.disabled).is_err());
    assert_eq!(std::fs::read(&path).expect("read"), other);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_ios_profile_names_are_the_ones_android_knows_of() {
    let names: Vec<&str> = PROFILES.iter().map(|p| p.name).collect();
    assert_eq!(names, sim_trace::launchd_profiles::IOS_PROFILES);
    for p in PROFILES {
        let jobs: Vec<&str> = sim_trace::launchd_profiles::jobs(p.name).iter().map(|j| j.label).collect();
        assert_eq!(jobs, p.disabled, "{}", p.name);
    }
}

#[test]
fn settle_rules_read_their_keys() {
    let none = || -> Result<Shapers, String> { Err("unused".into()) };
    let plan = boot_plan(&json!({"settle": true}), 1, false, none).expect("boot");
    assert_eq!(plan.settle, Some(crate::settle::Rule::default()), "foreground CPU by default");
    let p = json!({"settle": true, "settle_cpu_pct": 5.0, "settle_window_s": 20, "settle_foreground": false});
    let rule = boot_plan(&p, 1, false, none).expect("boot").settle.expect("settle");
    assert_eq!(rule, crate::settle::Rule { cpu_pct: 5.0, window: Duration::from_secs(20), foreground: false });
    let rule = settle_rule(&json!({"cpu_pct": 7.0, "window_s": 3, "foreground": false}), "").expect("settle");
    assert_eq!(rule, crate::settle::Rule { cpu_pct: 7.0, window: Duration::from_secs(3), foreground: false });
    assert!(settle_rule(&json!({"settle_foreground": false}), "").expect("settle").foreground, "settle's own keys have no prefix");
    // A mistyped option is refused, not silently replaced by the default.
    for bad in [
        json!({"settle": true, "settle_foreground": "true"}),
        json!({"settle": true, "settle_foreground": 1}),
        json!({"settle": true, "settle_cpu_pct": "5"}),
        json!({"settle": true, "settle_window_s": -1}),
    ] {
        assert!(boot_plan(&bad, 1, false, none).is_err(), "{bad}");
    }
    assert!(settle_rule(&json!({"foreground": "yes"}), "").is_err());
}

#[test]
fn a_settle_result_reports_background_and_foreground_cpu() {
    let mut settler = crate::settle::Settler::new(crate::settle::Rule::default());
    let tree = |total_s, background_s| crate::settle::Tree {
        cpu: [(1, crate::settle::Cpu { total_s, background_s })].into(),
        springboard: true,
        ..Default::default()
    };
    settler.push(0.0, tree(0.0, 0.0));
    settler.push(10.0, tree(3.0, 2.0));
    let mut r = json!({});
    put_load(&mut r, &settler);
    assert_eq!(
        r,
        json!({"procs": 1, "cpu_pct": 30.0, "background_cpu_pct": 20.0, "foreground_cpu_pct": 10.0, "cpu_s": 3.0,
               "background_cpu_s": 2.0})
    );
    let rule = crate::settle::Rule { foreground: true, ..Default::default() };
    assert_eq!(
        crate::settle::not_settled(&settler, rule, Duration::from_secs(60)),
        "device did not settle within 60s (10 % of a core in the foreground over the last 10s)"
    );
    assert_eq!(
        crate::settle::not_settled(&settler, crate::settle::Rule { foreground: false, ..Default::default() }, Duration::from_secs(60)),
        "device did not settle within 60s (30 % of a core over the last 10s)"
    );
}

#[test]
fn a_missing_udid_is_reported_as_typed() {
    let lower = "0000aaaa-bbbb-cccc-dddd-eeeeffff0000";
    let upper = lower.to_ascii_uppercase();
    let missing = || format!("no device matches `{upper}`");
    assert_eq!(as_typed(missing(), &json!({"device": lower})), format!("no device matches `{lower}`"));
    assert_eq!(as_typed(missing(), &json!({"device": upper})), missing());
    assert_eq!(as_typed("other".into(), &json!({"device": "booted"})), "other");
    assert_eq!(as_typed(missing(), &json!({})), missing());
}

#[test]
fn a_pid_must_be_an_integer_and_excludes_bundle_id() {
    let tree = [10, 20];
    assert_eq!(app_pid(&tree, &json!({"pid": 20})), Ok(20));
    assert_eq!(app_pid(&tree, &json!({"pid": "20"})), Err("pid must be an integer".into()));
    assert_eq!(app_pid(&tree, &json!({"pid": 2.5})), Err("pid must be an integer".into()));
    assert_eq!(app_pid(&tree, &json!({"bundle_id": "a.b", "pid": "x"})), Err("pid must be an integer".into()));
    assert_eq!(app_pid(&tree, &json!({"bundle_id": "a.b", "pid": 20})), Err("give `bundle_id` or `pid`, not both".into()));
    assert_eq!(app_pid(&tree, &json!({})), Err("give `bundle_id` or `pid`".into()));
}
