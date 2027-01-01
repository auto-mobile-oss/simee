//! What the iOS backend's tests drive through the table (#2633).

mod ios {
    #![allow(unused_imports)]
    mod of_source {
        #![allow(unused_imports)]
        pub(super) use crate::inspect::with_proxies;
        pub(super) use crate::ios_logs::{LogPipe, LogSource, LogStreams};
        pub(super) use crate::params::{
            PointerRequest, button, crown_delta, display, err, image_result, need_bool, need_str, opt_bool, opt_edge, opt_form_factor,
            opt_orientation, opt_u64, pairs, pencil_request, pointer_request, remote_swipe_samples, screenshot_result, scroll_params,
            shot_shape, str_param, strings, swipe_samples, tap_samples, touch_sample,
        };
        pub(super) use crate::pointer_mark::{self, PointerMark};
        pub(super) use crate::refuse_early::{
            Route, TypeRequest, ca_debug_request, carplay_edge, exec_request, gesture_screen, key_usage, no_stock_keys, open_url_route,
            opt_panel, select_request, type_request, vision_command,
        };
        pub(super) use crate::settle::options as settle_options;
        pub(super) use crate::settle::{Settled, put_load, round, rule as settle_rule};
        pub(super) use base64::Engine as _;
        #[cfg(test)]
        pub(super) use golden::options_text as golden_options_text;
        pub(super) use golden::{ClonePlan, clones_for_boot, discard_clones, registry_or_empty as golden_registry};
        pub(super) use serde_json::{Value, json};
        pub(super) use sim_api_engine::ios::*;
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
        pub(super) use sim_prefs_links::{Opener, PerSet};
        pub(super) use std::path::Path;
        pub(super) use std::sync::Arc;
        pub(super) use std::sync::atomic::{AtomicU64, Ordering};
        pub(super) use std::thread::sleep;
        pub(super) use std::time::{Duration, Instant};
    }
    use crate::ios_service::{NO_SERVICE, WHEN_SIMULATORS_RUN};
    use of_source::*;
    use sim_api_engine::ios::testing::*;
    use sim_api_engine::ios::{profile, service};
    use std::time::Duration;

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
                // In pixels; the shared `size` is `content_size`'s.
                "external_display" => {
                    p["action"] = json!("on");
                    p["size"] = json!("1920x1080");
                }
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
            // Not in `every_param`: elsewhere `app` is another name for an app's id.
            if *method == "host_app_push" {
                p["app"] = json!("/nonexistent/simee-409.app");
            }
            let result = crate::table::call(&mut s, method, &p);
            let seen = seen.lock().expect("seen").clone();
            opened.push((*method, seen, result.err().unwrap_or_default()));
        }
        opened
    }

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
            // `host_app` connects only to take an app from a device.
            ("from_device", UDID),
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

    #[test]
    fn the_slim_profile_keeps_what_simee_methods_need() {
        crate::table::register_table();
        let slim = profile("slim").expect("slim");
        for (method, jobs) in NEEDED_BY_METHODS {
            assert!(crate::table::methods().iter().any(|(m, ..)| m == method), "`{method}` is a method");
            for job in *jobs {
                assert!(!slim.disabled.contains(job), "`{method}` needs {job}");
            }
        }
    }
}

mod ctrlproxy {
    #![allow(unused_imports)]
    use serde_json::{Value, json};
    use sim_api_engine::ios::ctrlproxy::*;
    use sim_core::platform::Platform;

    #[test]
    fn ctrlproxy_has_both_paths_on_android_and_ios() {
        assert_eq!(crate::methods::platforms("ctrlproxy"), &[Platform::Android, Platform::Ios]);
        assert_eq!(
            crate::backend::help("ctrlproxy"),
            Some(json!({"android": {"native": "all", "stock": "all"}, "ios": {"native": "all", "stock": "all"}}))
        );
    }
}

mod keychain {
    #![allow(unused_imports)]
    use serde_json::{Value, json};
    use sim_api_engine::ios::keychain::*;
    use sim_core::platform::Platform;

    #[test]
    fn keychain_items_is_ios_only_with_two_paths() {
        assert_eq!(crate::methods::platforms("keychain_items"), &[Platform::Ios]);
        assert_eq!(crate::backend::help("keychain_items"), Some(json!({"ios": {"native": "all", "stock": "all"}})));
    }
}

mod shake {
    #![allow(unused_imports)]
    use serde_json::{Value, json};
    use sim_api_engine::ios::shake::*;
    use sim_core::platform::Platform;

    #[test]
    fn shake_has_both_paths_on_ios_and_android_keeps_one() {
        assert_eq!(crate::methods::platforms("shake"), &Platform::ALL);
        assert_eq!(crate::backend::help("shake"), Some(json!({"ios": {"native": "all", "stock": "all"}})));
    }
}

mod siri {
    #![allow(unused_imports)]
    use serde_json::{Value, json};
    use sim_api_engine::ios::siri::*;
    use sim_core::platform::Platform;

    #[test]
    fn siri_is_ios_only_with_a_native_path() {
        assert_eq!(crate::methods::platforms("siri"), &[Platform::Ios]);
        assert_eq!(crate::backend::help("siri"), Some(json!({"ios": {"native": "all", "stock": "missing"}})));
    }
}
