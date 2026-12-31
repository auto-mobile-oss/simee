//! `simee-api-engine`'s `backend::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use sim_api_engine::backend::*;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_core::backend::{Declared, Requested, Support};
    pub(super) use sim_core::platform::Platform;
    pub(super) use sim_api_base::parity::parity_ignored;
}
use of_source::*;


/// The method table's parameters of `method`.
fn params_of(method: &str) -> &'static str {
    crate::METHODS.iter().find(|(m, _, _)| *m == method).map(|(_, p, _)| *p).unwrap_or_else(|| panic!("{method} isn't in METHODS"))
}

#[test]
fn every_declared_method_takes_backend_and_every_method_that_takes_it_is_declared() {
    let param = format!("backend?({})", Requested::CHOICES);
    for (m, platform, native, stock) in &rows().collect::<Vec<_>>() {
        assert!(params_of(m).contains(&param), "{m} declares two backends: its METHODS parameters need `{param}`");
        assert!(native.exists() || stock.exists(), "{m} on {} declares neither path", platform.as_str());
        assert!(crate::methods::platforms(m).contains(platform), "{m} declares {} but doesn't run there", platform.as_str());
    }
    for (m, params, _) in crate::METHODS {
        if params.contains("backend?") {
            assert!(is_declared(m), "{m} takes `backend` but declares no paths in backend::DECLARED");
        }
    }
}

/// Each declared method's platform backend calls [`run`] with its name in its dispatcher:
/// Android's is also driven on a fake emulator (`android.rs`' tests); iOS's only builds on
/// macOS with a real simulator service, so its arm is read from the source.
/// A method served by its own module (`android_connectivity.rs`) calls `backend::run("<method>", ...)` there.
#[test]
fn every_declared_method_dispatches_through_run() {
    for (m, platform, _, _) in &rows().collect::<Vec<_>>() {
        let source = match platform {
            Platform::Ios => {
                [
                    sim_api_engine::SOURCE_IOS_RS,
                    sim_api_engine::SOURCE_IOS_TEXT_RS,
                    sim_api_engine::SOURCE_IOS_READY_RS,
                    sim_api_engine::SOURCE_IOS_RELOCATE_RS,
                    sim_api_engine::SOURCE_IOS_SHAKE_RS,
                    sim_api_engine::SOURCE_IOS_SIRI_RS,
                    sim_api_engine::SOURCE_IOS_CTRLPROXY_RS,
                    sim_api_engine::SOURCE_IOS_KEYCHAIN_RS,
                    sim_api_engine::SOURCE_IOS_STOCK_APPS_RS,
                    sim_api_engine::SOURCE_IOS_STOCK_LIFECYCLE_RS,
                    sim_api_engine::SOURCE_IOS_STOCK_SETTINGS_RS,
                    sim_api_engine::SOURCE_IOS_STOCK_TOOLS_RS,
                    sim_api_engine::SOURCE_OBSERVE_RS,
                    sim_api_engine::SOURCE_FOCUS_NAVIGATE_RS,
                    sim_api_engine::SOURCE_SCREEN_READER_NAV_RS,
                    sim_api_engine::SOURCE_SDK_EVENTS_RS,
                    sim_api_engine::SOURCE_SYSTEM_ALERT_IOS_RS,
                    sim_api_engine::SOURCE_IOS_RESOURCES_RS,
                    sim_api_engine::SOURCE_IOS_PUSH_READINESS_RS,
                    sim_api_engine::SOURCE_HOST_APP_IOS_RS,
                    sim_api_engine::SOURCE_PROTOTYPE_RS].concat()
            }
            Platform::Android => {
                [
                    sim_api_engine::SOURCE_OBSERVE_RS,
                    sim_api_engine::SOURCE_FOCUS_NAVIGATE_RS,
                    sim_api_engine::SOURCE_SCREEN_READER_NAV_RS,
                    sim_api_engine::SOURCE_SDK_EVENTS_RS,
                    sim_api_engine::SOURCE_ANDROID_RS,
                    sim_api_engine::SOURCE_PROTOTYPE_RS,
                    sim_api_engine::SOURCE_BLE_PERIPHERAL_RS,
                    sim_api_engine::SOURCE_ADD_FILES_RS,
                    sim_api_engine::SOURCE_CONTENT_SEED_RS,
                    include_str!("../android_widgets.rs"),
                    sim_api_engine::SOURCE_HOST_APP_RS,
                    sim_api_engine::SOURCE_HOST_TEST_RS,
                    include_str!("../android_test.rs"),
                    sim_api_engine::SOURCE_SYSTEM_ALERT_RS].concat()
            }
        };
        // The Android modules below this crate hand over their own source.
        let source = match platform {
            Platform::Ios => source.to_owned(),
            Platform::Android => [source.as_str(), sim_api_android::DISPATCH_SOURCE].concat(),
        };
        // An app's lifecycle (#2442): one module per platform runs each of its methods by name.
        if crate::app_state::METHODS.contains(m) {
            let module = match platform {
                Platform::Ios => sim_api_engine::SOURCE_IOS_APP_STATE_RS,
                Platform::Android => sim_api_android::APP_STATE_SOURCE,
            };
            assert!(module.contains("crate::backend::run(\n        method,"), "{m} on {} doesn't call backend::run", platform.as_str());
            continue;
        }
        // They run in `simee-api-record`, whose own test reads its source.
        if matches!(*m, "record_start" | "record_stop") {
            continue;
        }
        // They run in `simee-api-tooling`, which has no device: `xcode_install`, `xcode_get` and `setup`'s tests hold them to both paths.
        if matches!(*m, "tooling_xcode" | "tooling_setup_plan" | "tooling_setup") {
            continue;
        }
        // Each read is an `observe` call with the caller's `backend`, which picks the path (#4768).
        if matches!(*m, "wait_for" | "set_ui_state" | "notification" | "share_sheet") {
            continue;
        }
        // The arm itself, or a call in it or in a module at any depth (`wait_idle` runs its
        // wait after the pick; `boot`'s `ready: "ui"` runs after the boot).
        let arm = format!("\"{m}\" => crate::backend::run(\n");
        let named = format!("\"{m}\",");
        let call = source.split("crate::backend::run(\n").skip(1).any(|rest| rest.trim_start().starts_with(&named));
        // `keyboard.rs` serves its methods through one call per platform, given the method's name.
        let keyboard =
            crate::keyboard::is_method(m) && sim_api_engine::SOURCE_KEYBOARD_RS.contains("crate::backend::run(\n                method,");
        // `a11y_tree` and `a11y_element` run through one call per platform, given the method's name.
        let a11y = matches!(*m, "a11y_tree" | "a11y_element" | "a11y_audit")
            && match platform {
                Platform::Ios => sim_api_engine::SOURCE_IOS_RS
                    .contains("crate::backend::run(\n            method,\n            sim_core::platform::Platform::Ios,"),
                Platform::Android => sim_api_engine::SOURCE_ANDROID_RS
                    .contains("crate::backend::run(\n        method,\n        sim_core::platform::Platform::Android,"),
            };
        // `highlight` is host drawing, the same on both platforms: one call in its own module.
        let highlight =
            crate::highlight::is_method(m) && sim_api_engine::SOURCE_HIGHLIGHT_RS.contains("crate::backend::run(\n        \"highlight\",");
        // `sdk_request` and `sdk_capabilities` run through one call, given the method's name.
        let sdk = crate::sdk_request::is_method(m) && sim_api_engine::SOURCE_SDK_REQUEST_RS.contains("crate::backend::run(\n        method,");
        // `trace` and `trace_start` run through one call per platform, given the method's name.
        let trace = crate::trace::is_method(m) && sim_api_engine::SOURCE_TRACE_RS.contains("crate::backend::run(\n        method,");
        // iOS's clipboard methods run through one call (`ios.rs`'s `clipboard`), given the method's name.
        let clipboard = matches!(*m, "clipboard_get" | "clipboard_set")
            && sim_api_engine::SOURCE_IOS_RS.contains("crate::backend::run(\n        method,\n        sim_core::platform::Platform::Ios,");
        assert!(
            source.contains(&arm) || call || keyboard || highlight || a11y || sdk || trace || clipboard,
            "{m} declares two backends on {} but its arm doesn't call backend::run",
            platform.as_str()
        );
    }
}

#[test]
fn mutating_is_the_catalogs_effect() {
    assert!(!mutating("screenshot"), "a read never runs twice: it may fall back after a failure");
    assert!(mutating("install") && mutating("tap"));
    assert!(mutating("no_such_method"), "unclassified counts as mutating");
    for (m, platform, _, _) in &rows().collect::<Vec<_>>() {
        assert_eq!(declared(m, *platform).map(|d| d.mutating), Some(mutating(m)));
    }
}

#[test]
fn a_bypass_refuses_backend() {
    assert!(
        refuse_on_bypass("screenshot", &json!({"backend": "stock"}), "on display car").expect_err("refused").contains("display car")
    );
    assert_eq!(refuse_on_bypass("screenshot", &json!({}), "on display car"), Ok(()));
    assert_eq!(refuse_on_bypass("scroll", &json!({"backend": "stock"}), "x"), Ok(()), "check_param refuses that one");
}

#[test]
fn help_lists_each_path_per_platform() {
    assert_eq!(
        help("screenshot"),
        Some(json!({"android": {"native": "all", "stock": "all"}, "ios": {"native": "all", "stock": "all"}}))
    );
    assert_eq!(help("scroll"), None, "one path: no backends");
}

#[test]
fn the_parameter_is_checked_before_the_call() {
    assert_eq!(check_param("screenshot", &json!({"backend": "stock"})), Ok(()));
    assert_eq!(check_param("scroll", &json!({})), Ok(()));
    assert!(check_param("screenshot", &json!({"backend": "adb"})).expect_err("bad").contains("auto|native|stock"));
    assert!(check_param("screenshot", &json!({"backend": 1})).is_err());
    let e = check_param("scroll", &json!({"backend": "native"})).expect_err("one path");
    assert!(e.contains("`scroll` has one path"), "{e}");
}

#[test]
fn run_stamps_the_path_and_the_fallback() {
    let both = |p: &Value| {
        run(
            "screenshot",
            Platform::Android,
            p,
            &mut (),
            |_| None,
            (|_: &mut ()| Err::<(), _>("no console".to_owned()), |_: &mut (), ()| Ok(Value::Null)),
            (|_: &mut ()| Ok(()), |_: &mut (), ()| Ok(json!({"width": 1}))),
        )
    };
    assert_eq!(both(&json!({})), Ok(json!({"width": 1, "backend_used": "stock", "fallback_reason": "native failed: no console"})));
    assert_eq!(both(&json!({"backend": "native"})), Err("no console".into()));
    assert_eq!(both(&json!({"backend": "stock"})), Ok(json!({"width": 1, "backend_used": "stock"})));
    let ok = || (|_: &mut ()| Ok(()), |_: &mut (), ()| Ok(Value::Null));
    let undeclared = run("scroll", Platform::Android, &json!({"backend": "stock"}), &mut (), |_| None, ok(), ok());
    assert!(undeclared.expect_err("no stock").contains("no stock path"));
}

/// iOS's accessibility tree (#2746): native is observe's in-device helper, stock the host's
/// accessibility translator; `auto` reads through the helper and falls back to the translator
/// (a read, so a failed act may fall back too). Android has its UI server and the dump.
#[test]
fn a11y_reads_by_two_paths_on_each_platform() {
    for m in ["a11y_tree", "a11y_element"] {
        for platform in [Platform::Android, Platform::Ios] {
            let d = declared(m, platform).unwrap_or_else(|| panic!("{m} has two paths on {}", platform.as_str()));
            assert_eq!((d.native, d.stock, d.mutating), (Support::All, Support::All, false), "{m}");
        }
        let both = json!({"native": "all", "stock": "all"});
        assert_eq!(help(m), Some(json!({"android": both, "ios": both})), "{m}");
    }
    let read = |p: &Value| {
        run(
            "a11y_tree",
            Platform::Ios,
            p,
            &mut (),
            |_| None,
            (|_: &mut ()| Ok(()), |_: &mut (), ()| Err::<Value, _>("helper didn't start".to_owned())),
            (|_: &mut ()| Ok(()), |_: &mut (), ()| Ok(json!({"source": "ax"}))),
        )
    };
    assert_eq!(
        read(&json!({})),
        Ok(json!({"source": "ax", "backend_used": "stock", "fallback_reason": "native failed: helper didn't start"}))
    );
    assert_eq!(read(&json!({"backend": "native"})), Err("helper didn't start".into()));
}
