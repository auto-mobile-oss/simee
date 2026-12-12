//! Which methods work on a physical Android device (#3347). Every method that reaches Android
//! states it, as `platforms` does for the platforms: [`Physical::Supported`], or
//! [`Physical::Unsupported`] with the reason. A method missing from both tables fails a test, so
//! there is no default. A call on a physical device to an unsupported method answers
//! `unsupported: <reason>`; `help` and docs/api.md show the support.
//!
//! "Supported" means the method has a path that needs only the device and adb (or runs on the host
//! alone), not the emulator's console, guest agent or display socket. No backend lists a physical
//! device yet (the kind is #2502's), so [`DeviceInfo::physical`](sim_core::device::DeviceInfo) is
//! never set and nothing here changes a call on an emulator. iOS physical support (#2426) will use
//! the same field.

use serde_json::{Value, json};
use sim_core::platform::Platform;

use crate::methods::{Session, platforms, resolve};
use crate::params::str_param;

/// Whether a method works on a physical device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Physical {
    Supported,
    /// Why not.
    Unsupported(&'static str),
}

const EMULATOR_ONLY: &str = "a physical device isn't an AVD: simee creates, boots and manages only its own emulator images";
const CONSOLE_ONLY: &str = "it drives the emulator console, which a physical device doesn't have";
const VIRTUAL_DEVICE_ONLY: &str =
    "it uses the emulator's own virtual devices (camera scene, audio device, display socket), which a physical device doesn't have";
const HYPERVISOR_ONLY: &str = "it samples from simee's emulator (emu) and its hypervisor, which a physical device doesn't have";
const EMU_CHANNEL_ONLY: &str =
    "it runs through simee's emulator (emu): its clipboard pipe or its display frames, which a physical device doesn't have";
const SHAPER_ONLY: &str = "shaping goes through the emulator console's network speed and delay, which a physical device doesn't have";

/// The methods that can't run on a physical device, with the reason.
pub(crate) const UNSUPPORTED: &[(&str, &str)] = &[
    ("create", EMULATOR_ONLY),
    ("delete", EMULATOR_ONLY),
    ("boot", EMULATOR_ONLY),
    ("boot_many", EMULATOR_ONLY),
    ("park", EMULATOR_ONLY),
    ("unpark", EMULATOR_ONLY),
    ("clone", EMULATOR_ONLY),
    ("rename", EMULATOR_ONLY),
    ("export", EMULATOR_ONLY),
    ("import", EMULATOR_ONLY),
    ("erase", EMULATOR_ONLY),
    ("reset", EMULATOR_ONLY),
    ("shutdown", EMULATOR_ONLY),
    ("device_types", EMULATOR_ONLY),
    ("runtimes", EMULATOR_ONLY),
    ("admission_check", EMULATOR_ONLY),
    ("console", CONSOLE_ONLY),
    ("sensor", CONSOLE_ONLY),
    ("battery", CONSOLE_ONLY),
    ("cellular", CONSOLE_ONLY),
    ("phone_call", CONSOLE_ONLY),
    ("sms", CONSOLE_ONLY),
    ("location", CONSOLE_ONLY),
    ("location_route", CONSOLE_ONLY),
    ("shake", CONSOLE_ONLY),
    ("motion_trace", CONSOLE_ONLY),
    ("fold", CONSOLE_ONLY),
    ("xr", CONSOLE_ONLY),
    ("stylus", CONSOLE_ONLY),
    ("rotary", CONSOLE_ONLY),
    ("touchpad", CONSOLE_ONLY),
    ("car_start", CONSOLE_ONLY),
    ("car_stop", CONSOLE_ONLY),
    ("vehicle", CONSOLE_ONLY),
    ("biometric", CONSOLE_ONLY),
    ("camera_sources", VIRTUAL_DEVICE_ONLY),
    ("camera_link", VIRTUAL_DEVICE_ONLY),
    ("camera_unlink", VIRTUAL_DEVICE_ONLY),
    ("camera_links", VIRTUAL_DEVICE_ONLY),
    ("audio_event", VIRTUAL_DEVICE_ONLY),
    ("audio_capture_start", VIRTUAL_DEVICE_ONLY),
    ("audio_capture_stop", VIRTUAL_DEVICE_ONLY),
    ("audio_mute", VIRTUAL_DEVICE_ONLY),
    ("audio_wait", VIRTUAL_DEVICE_ONLY),
    ("stream_start", VIRTUAL_DEVICE_ONLY),
    ("stream_status", VIRTUAL_DEVICE_ONLY),
    ("stream_stop", VIRTUAL_DEVICE_ONLY),
    ("streams", VIRTUAL_DEVICE_ONLY),
    ("profile_vm", HYPERVISOR_ONLY),
    ("memory", CONSOLE_ONLY),
    ("frames", CONSOLE_ONLY),
    ("clipboard_get", EMU_CHANNEL_ONLY),
    ("clipboard_set", EMU_CHANNEL_ONLY),
    ("touch_latency", EMU_CHANNEL_ONLY),
    ("network_shape", SHAPER_ONLY),
];

/// The other methods that reach Android: they work on a physical device.
pub(crate) const SUPPORTED: &[&str] = &[
    "prototype",
    "help",
    "identity",
    "host",
    "doctor",
    "devices_usage",
    "form_factors",
    "devices",
    "tooling_inventory",
    "tooling_check",
    "tooling_install",
    "tooling_stage",
    "tooling_apply",
    "tooling_rollback",
    "tooling_cleanup",
    "storage",
    "reclaim",
    "storage_mark",
    "tooling_policy",
    "tooling_pin",
    "scene_get",
    "scene_set",
    "scene_play",
    "scene_record",
    "scene_describe",
    "scene_render",
    "scene_locate",
    "scene_tap",
    "farm_status",
    "farm_ceiling",
    "device_lease",
    "journal",
    "journal_revert",
    "highlight",
    "settle",
    "profile",
    "app_export",
    "app_import",
    "link",
    "unlink",
    "links",
    "link_status",
    "perf_series",
    "perf_metrics",
    "perf_records",
    "perf_record",
    "perf_record_open",
    "perf_record_delete",
    "mem_artifacts",
    "mem_artifact",
    "mem_artifact_delete",
    "perf_retention",
    "perf_check",
    "perf_baseline",
    "perf_baselines",
    "screen",
    "safe_area",
    "screenshot",
    "thumbnail",
    "wait_idle",
    "frame_stats",
    "record_start",
    "record_stop",
    "record_status",
    "record_mark",
    "record_ring",
    "record_save",
    "recordings",
    "recording",
    "recording_events",
    "recording_frame",
    "recording_attach",
    "recording_export",
    "recording_delete",
    "contrast_check",
    "screenshot_compare",
    "screen_compare",
    "gym_check",
    // The SDK channel reaches a phone through an `adb reverse` port (#3338, docs/design/sdk-channel.md).
    "sdk_request",
    "sdk_capabilities",
    // Each step is a call that declares its own support (#3339).
    "plan_run",
    "plan_status",
    "plan_cancel",
    // Pools hold simulators and emulators only; the pool runner names no physical device (#3435).
    "pools",
    "pool_run",
    "a11y_tree",
    "a11y_element",
    "tap",
    "swipe",
    "scroll",
    "pinch",
    "multi_touch",
    "drag_path",
    "drag_and_drop",
    "touch",
    "button",
    "type",
    "key",
    "open_url",
    "install",
    "uninstall",
    "launch",
    "terminate",
    "app_state",
    "wait_for_app_state",
    "background_app",
    "crash_app",
    "startup_time",
    "apps",
    "app_info",
    "appearance",
    "screen_awake",
    "privacy",
    "push",
    "status_bar",
    "clear_status_bar",
    "content_size",
    "display_density",
    "tasks",
    "window_mode",
    "widgets",
    "users",
    "getprop",
    "wear",
    "settings",
    "content",
    "system",
    "clock",
    "ime",
    "connectivity",
    "jobs",
    "alarms",
    "push_file",
    "pull_file",
    "display_profile",
    "screen_lock",
    "ctrlproxy",
    "haptics",
    "locale",
    "add_media",
    "add_files",
    "increase_contrast",
    "accessibility",
    "accessibility_reset",
    "hardware_keyboard",
    "memory_warning",
    "notify",
    "intent",
    "app_links",
    "exec",
    "logs",
    "processes",
    "kill",
    "connections",
    "traffic",
    "mem_leaks",
    "mem_heap",
    "mem_vmmap",
    "mem_meminfo",
    "mem_alloc_sites",
    "ui_updates",
    "method_trace",
    "containers",
    "ls",
    "read",
    "write",
    "rm",
    "du",
    "clear_container",
    "prefs_stores",
    "prefs_read",
    "prefs_write",
    "prefs_delete",
    "prefs_batch",
    "prefs_watch",
    "sdk_events",
    "observe",
    "watch",
    "observe_stop",
    "act",
    "global_action",
    "hit_test",
    "foreground",
    "wake_and_unlock",
    "keyboard",
    "ime_action",
    "system_alert",
    "db_list",
    "db_tables",
    "db_query",
    "db_exec",
    "crash_reports",
    "failures_watch",
    "info",
    "network_state",
    "network_flows",
    "network_mock",
    "network_mocks",
    "network_breakpoints",
    "network_paused",
    "network_release",
    "network_har",
    "network_replay",
    "network_inspect",
    "network_clear",
    "port_reverse",
    "fault",
    "app_ops",
    "notification_policy",
    "notifications",
    "notification_post",
    "app_compat",
    "fault_state",
    "inspect_ca",
    "certs",
    "cert_install",
    "cert_remove",
    "audio_state",
    "audio_volume",
    "audio_transcribe",
    "environment",
    "device_finish",
    "rotate",
    "select",
    // Only adb: getprop, dumpsys, the signing ranges and `adb install-multiple` (simee's own client is absent, so auto falls back to stock).
    "car_prepare",
];

/// How `method` fares on a physical Android device; `None` for a method Android devices don't have.
pub fn physical(method: &str) -> Option<Physical> {
    if let Some((_, why)) = UNSUPPORTED.iter().find(|(m, _)| *m == method) {
        return Some(Physical::Unsupported(why));
    }
    SUPPORTED.contains(&method).then_some(Physical::Supported)
}

/// `help`'s `physical` entry: `{supported: true}` or `{supported: false, reason}`; absent where the
/// method doesn't reach Android.
pub(crate) fn help(method: &str) -> Option<Value> {
    Some(match physical(method)? {
        Physical::Supported => json!({"supported": true}),
        Physical::Unsupported(why) => json!({"supported": false, "reason": why}),
    })
}

/// docs/api.md's cell: `yes`, `no: <reason>`, or empty for a method Android doesn't have.
pub fn cell(method: &str) -> String {
    match physical(method) {
        None => String::new(),
        Some(Physical::Supported) => "yes".into(),
        Some(Physical::Unsupported(why)) => format!("no: {why}"),
    }
}

/// Refuses an unsupported method called on a physical Android device. Only methods that can't run
/// there look the device up, so every other call costs nothing.
pub(crate) fn refuse(s: &mut Session, method: &str, p: &Value) -> Result<(), String> {
    let Some(Physical::Unsupported(why)) = physical(method) else { return Ok(()) };
    if !platforms(method).contains(&Platform::Android) || p.get("device").is_none() {
        return Ok(());
    }
    let name = str_param(p, "device").unwrap_or("booted");
    // A device that doesn't resolve is the method's own error to report.
    #[cfg(test)]
    if s.fake_physical.iter().any(|u| u == name) {
        return Err(format!("unsupported: `{method}` isn't available on the physical device `{name}`: {why}"));
    }
    let Ok((Platform::Android, udid)) = resolve(s, p) else { return Ok(()) };
    if is_physical(s, &udid) {
        return Err(format!("unsupported: `{method}` isn't available on the physical device `{name}`: {why}"));
    }
    Ok(())
}

fn is_physical(s: &mut Session, udid: &str) -> bool {
    #[cfg(test)]
    if s.fake_physical.iter().any(|u| u == udid) {
        return true;
    }
    s.android.backend().device(udid).is_ok_and(|d| d.info.physical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::METHODS;

    #[test]
    fn every_android_method_declares_physical_support() {
        let missing: Vec<&str> =
            METHODS.iter().map(|(m, ..)| *m).filter(|m| platforms(m).contains(&Platform::Android) && physical(m).is_none()).collect();
        assert!(missing.is_empty(), "declare physical support (SUPPORTED or UNSUPPORTED in physical.rs) for: {missing:?}");
    }

    #[test]
    fn declarations_name_real_android_methods_once() {
        let mut seen = std::collections::HashSet::new();
        for m in UNSUPPORTED.iter().map(|(m, _)| m).chain(SUPPORTED) {
            assert!(seen.insert(*m), "`{m}` is declared twice");
            assert!(METHODS.iter().any(|(name, ..)| name == m), "`{m}` is not a method");
            assert!(platforms(m).contains(&Platform::Android), "`{m}` doesn't reach Android");
        }
        assert!(UNSUPPORTED.iter().all(|(_, why)| !why.is_empty()));
    }

    #[test]
    fn a_method_android_lacks_has_no_entry() {
        assert_eq!(physical("mem_history"), None);
        assert_eq!(help("mem_history"), None);
        assert_eq!(cell("mem_history"), "");
    }

    #[test]
    fn help_and_the_cell_say_the_support() {
        assert_eq!(help("tap"), Some(json!({"supported": true})));
        assert_eq!(cell("tap"), "yes");
        let console = help("console").expect("console declares it");
        assert_eq!(console["supported"], json!(false));
        assert!(console["reason"].as_str().is_some_and(|r| r.contains("console")));
        assert!(cell("console").starts_with("no: "));
    }

    #[test]
    fn physical_flag_defaults_off() {
        let d: sim_core::device::DeviceInfo = serde_json::from_value(json!({
            "udid": "u", "name": "n", "state": "Shutdown", "runtime_id": "", "device_type_id": "",
            "available": true, "platform": "android", "form_factor": null, "sub_platform": null
        }))
        .expect("device");
        assert!(!d.physical);
        assert!(serde_json::to_value(&d).expect("json").get("physical").is_none());
    }

    #[test]
    fn a_physical_device_refuses_the_console_with_its_reason() {
        let mut s = Session::default();
        s.fake_physical.push("pixel-usb".into());
        let err = crate::call_method(&mut s, "console", &json!({"device": "pixel-usb", "command": "help"})).expect_err("refused");
        assert!(err.starts_with("unsupported: `console` isn't available on the physical device `pixel-usb`: "), "{err}");
        assert!(err.contains(CONSOLE_ONLY), "{err}");
        // Neighboring behavior: a supported method is not refused here, and an emulator isn't a physical device.
        assert_eq!(refuse(&mut s, "tap", &json!({"device": "pixel-usb"})), Ok(()));
        assert_eq!(refuse(&mut s, "console", &json!({"device": "emulator-5554"})), Ok(()));
        assert_eq!(refuse(&mut s, "console", &json!({})), Ok(()));
    }

    #[test]
    fn help_lists_the_support_of_every_android_method() {
        let table = crate::call_method(&mut Session::default(), "help", &json!({})).expect("help");
        let find = |m: &str| table.as_array().expect("rows").iter().find(|r| r["method"] == m).expect("row").clone();
        assert_eq!(find("tap")["physical"], json!({"supported": true}));
        assert_eq!(find("console")["physical"]["supported"], json!(false));
        assert!(find("console")["physical"]["reason"].is_string());
        assert!(find("mem_history").get("physical").is_none());
        for row in table.as_array().expect("rows") {
            let on_android = row["platforms"].as_array().expect("platforms").contains(&json!("android"));
            assert_eq!(row.get("physical").is_some(), on_android, "{}", row["method"]);
        }
    }

    /// Methods whose help text names emu only as an optional faster path, an extra, or a host check;
    /// each works on a physical device through adb or on the host alone.
    const EMU_MENTIONED_ONLY_AS_OPTIONAL: &[&str] = &[
        // Host-side: report on this machine and its devices.
        "doctor",
        "devices",
        "devices_usage",
        "link",
        "audio_state",
        // Android's adb path stands on its own; emu adds rows or audio.
        "record_start",
        "connections",
        "network_inspect",
        "network_clear",
    ];

    /// Whether the method has an adb path on Android beside any emu one (`backend::DECLARED`).
    fn has_stock_path(method: &str) -> bool {
        crate::backend::declared(method, Platform::Android).is_some_and(|d| d.stock != sim_core::backend::Support::Missing)
    }

    /// A method whose help text names simee's emulator or its hypervisor, with no adb path beside it, can't run on a physical device.
    #[test]
    fn methods_documented_as_needing_emu_are_unsupported() {
        let needs_emu = |doc: &str| {
            let words: Vec<&str> = doc.split(|c: char| !c.is_alphanumeric()).collect();
            words.contains(&"emu") || words.contains(&"VMM") || words.contains(&"hypervisor")
        };
        let wrong: Vec<&str> = METHODS
            .iter()
            .filter(|(m, _, doc)| {
                needs_emu(doc)
                    && matches!(physical(m), Some(Physical::Supported))
                    && !has_stock_path(m)
                    && !EMU_MENTIONED_ONLY_AS_OPTIONAL.contains(m)
            })
            .map(|(m, ..)| *m)
            .collect();
        assert!(wrong.is_empty(), "these docs name emu, the VMM or the hypervisor, so mark them UNSUPPORTED in physical.rs: {wrong:?}");
    }
}
