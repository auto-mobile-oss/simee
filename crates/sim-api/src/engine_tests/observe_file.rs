//! `simee-api-engine`'s `observe/tests.rs`: what calls through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use sim_api_engine::observe::*;
    pub(super) use std::collections::{HashMap, VecDeque};
    pub(super) use std::path::PathBuf;
    pub(super) use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
    pub(super) use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
    pub(super) use std::time::{Duration, Instant};
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_a11y::act::{Act, Acted, Global};
    pub(super) use sim_a11y::observe_view::{self, DisplaySel, ViewKey};
    pub(super) use sim_a11y::wire::{Frame, ObserveFrame};
    pub(super) use sim_android::Android;
    pub(super) use sim_core::platform::Platform;
    pub(super) use sim_core::ui_events::{Dedupe, Kind, UiEvent};
    pub(super) use sim_core::backend::Requested;
    pub(super) use sim_core::frame_stamp::{Prints, Stamp};
    pub(super) use crate::params::{need_str, opt_bool, str_param};
}
mod of_file {
    #![allow(unused_imports)]
    pub(super) use super::of_source::*;
    pub(super) use std::sync::atomic::AtomicUsize;
    pub(super) use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
    pub(super) use sim_core::ui_events::{Kind, UiEvent};
    pub(super) use crate::methods;
}
use of_file::*;

#[test]
fn every_method_is_listed_for_its_platforms() {
    for method in METHODS {
        // iOS's `act` runs node actions and text edits (#2429, #2434), its `global_action` home.
        assert_eq!(crate::platforms(method), Platform::ALL, "{method}");
        assert!(crate::METHODS.iter().any(|(m, ..)| m == method), "{method} is in the method table");
    }
}

use sim_api_engine::observe::testing::*;
use sim_api_engine::observe::METHODS;

/// A session with one Android AVD, `pixel`, not running.
fn avd_session(tag: &str) -> (methods::Session, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!("sim-api-observe-{}", std::process::id().to_string() + tag));
    let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let env = emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
    let mut android = sim_android::Android::new(env);
    android.running_dir = Some(root.join("running"));
    android.create("pixel", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
    (methods::Session::with_android(android), root)
}

#[test]
fn the_api_routes_each_method_to_the_devices_reader() {
    let (mut s, root) = avd_session("api");
    // The real Android reader: a device that isn't running says so, with its code.
    let whole = |method: &str| match method {
        "act" => json!({"device": "pixel", "window": 1, "key": "k", "action": "click"}),
        "global_action" => json!({"device": "pixel", "action": "back"}),
        "hit_test" => json!({"device": "pixel", "x": 1, "y": 1}),
        _ => json!({"device": "pixel"}),
    };
    for method in METHODS {
        let e = crate::table::call(&mut s, method, &whole(method)).expect_err(method);
        assert!(e.starts_with("not_booted: ") && e.contains("pixel"), "{method}: {e}");
    }
    let fake = Fake::default();
    s.observe.android = Box::new(fake.clone());
    assert_eq!(crate::table::call(&mut s, "observe", &json!({"device": "pixel"})).expect("observe")["seq"], 7);
    let first = crate::table::call(&mut s, "watch", &json!({"device": "pixel"})).expect("watch");
    assert_eq!(first["frames"][0]["frame"], "observe");
    let e = crate::table::call(&mut s, "watch", &json!({"device": "pixel", "wait_ms": "soon"})).expect_err("bad wait");
    assert!(e.contains("wait_ms"), "{e}");
    let stopped = crate::table::call(&mut s, "watch", &json!({"device": "pixel", "cursor": cursor(&first), "stop": true})).expect("stop");
    assert_eq!((stopped["ended"].clone(), stopped["stopped"].clone()), (json!(true), json!(true)));
    assert_eq!(fake.watches(), 1);
    assert_eq!(crate::table::call(&mut s, "observe_stop", &json!({"device": "pixel"})).expect("observe_stop")["stopped"], true);
    let _ = std::fs::remove_dir_all(root);
}
