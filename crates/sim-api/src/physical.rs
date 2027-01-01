//! Which methods work on a physical Android device (#3347). Every method that reaches Android
//! states it, as `platforms` does for the platforms: [`Physical::Supported`], or
//! [`Physical::Unsupported`] with the reason. A method missing from both tables fails a test, so
//! there is no default. A call on a physical device to an unsupported method answers
//! `unsupported: <reason>`; `help` and docs/api.md show the support.
//!
//! "Supported" means the method has a path that needs only the device and adb (or runs on the host
//! alone), not the emulator's console, guest agent or display socket. A physical Android device is
//! named by its adb serial (`resolve`, #2116; `devices` doesn't list it yet, #2502); its
//! [`DeviceInfo::physical`](sim_core::device::DeviceInfo) is set, and nothing here changes a call on
//! an emulator. iOS physical support (#2426) will use the same field.
//!
//! iOS has its own tables (`IOS_UNSUPPORTED`, `IOS_SUPPORTED`, [`physical_ios`]) because a method
//! on both platforms (`boot`) can differ: on an iPhone, `devicectl` or the runner covers the app,
//! process, log and file methods, and what only CoreSimulator, the simulator framebuffer and HID,
//! the injected shaper or a `simctl` override can do is refused with its reason (#3484).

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
const HOST_APP_VIRTUAL: &str = "it is for emulators and simulators so far: use `install` and `launch`";
const HYPERVISOR_ONLY: &str = "it samples from simee's emulator (emu) and its hypervisor, which a physical device doesn't have";
const EMU_CHANNEL_ONLY: &str =
    "it runs through simee's emulator (emu): its clipboard pipe or its display frames, which a physical device doesn't have";
const READER_EMU_ONLY: &str =
    "its touches go to an emulator's display; the stock path, the device's `uinput` command, hasn't been tried on a phone";
const SHAPER_ONLY: &str = "shaping goes through the emulator console's network speed and delay, which a physical device doesn't have";

const NEEDS_CORESIMULATOR: &str = "it creates, boots, erases or exports a simulator through CoreSimulator, which a physical iPhone isn't";
const NEEDS_SIM_DISPLAY: &str = "it needs the simulator's framebuffer and HID ports, which a physical iPhone doesn't have";
const NEEDS_SHAPER: &str = "it injects simee's shaper and proxy settings into the simulator's processes, which a physical iPhone can't run";
const NEEDS_SIM_PROCESS: &str =
    "it reads the simulator's processes, sockets, audio or cameras from the host, which a physical iPhone doesn't expose to it";
const NEEDS_SIM_FILES: &str = "it reads the app's entitlements, the device's log and its notification settings from the simulator's files on the host, and none of them can be read on a physical iPhone";
const NEEDS_SIMCTL_OVERRIDE: &str = "it is a `simctl` override of the simulator's own services, which a physical iPhone doesn't have";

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
    ("relocate", EMULATOR_ONLY),
    ("import", EMULATOR_ONLY),
    ("erase", EMULATOR_ONLY),
    ("reset", EMULATOR_ONLY),
    ("device_snapshot", EMULATOR_ONLY),
    ("shutdown", EMULATOR_ONLY),
    ("device_types", EMULATOR_ONLY),
    ("runtimes", EMULATOR_ONLY),
    ("runtimes_partial", EMULATOR_ONLY),
    ("admission_check", EMULATOR_ONLY),
    ("console", CONSOLE_ONLY),
    ("ble_peripheral", CONSOLE_ONLY),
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
    ("mic_source", VIRTUAL_DEVICE_ONLY),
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
    ("host_app_push", HOST_APP_VIRTUAL),
    ("touch_latency", EMU_CHANNEL_ONLY),
    ("screen_reader_nav", READER_EMU_ONLY),
    ("network_shape", SHAPER_ONLY),
];

/// The other methods that reach Android: they work on a physical device.
pub(crate) const SUPPORTED: &[&str] = &[
    // Runs an APK's activity on the host; names no device (#4487).
    "host_app",
    "host_app_setup",
    // Runs a module's tests on the host; names no device (#4486).
    "host_test",
    // Stock over adb on a phone, as `install` (#5475).
    "android_test",
    // Builds a project's app on the host; names no device (#4784).
    "build_app",
    "prototype",
    "keyboard_profiles",
    "help",
    "identity",
    "host",
    "doctor",
    "devtools",
    "devices_usage",
    "form_factors",
    "devices",
    "devices_partial",
    "tooling_inventory",
    "tooling_check",
    "tooling_install",
    "tooling_images",
    "tooling_sdk",
    "tooling_stage",
    "tooling_apply",
    "tooling_rollback",
    "tooling_cleanup",
    "tooling_setup_plan",
    "tooling_setup",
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
    "ready",
    "farm_ceiling",
    "shutdown_all",
    "device_lease",
    "journal",
    "journal_revert",
    "highlight",
    "settle",
    "profile",
    "device_resources",
    "app_export",
    "app_import",
    "link",
    "unlink",
    "links",
    "link_status",
    "perf_series",
    "perf_watch",
    "perf_metrics",
    "perf_records",
    "perf_record",
    "perf_record_open",
    "perf_record_delete",
    "perf_record_query",
    "perf_record_compare",
    "mem_artifacts",
    "mem_artifact",
    "mem_artifact_delete",
    "perf_retention",
    "perf_check",
    "perf_baseline",
    "perf_baselines",
    // perfetto over the adb binary (#668).
    "trace_start",
    "trace_stop",
    "trace",
    "traces",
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
    "record_track_append",
    "record_ring",
    "record_save",
    "recordings",
    "recording",
    "recording_events",
    "recording_frame",
    "recording_motion",
    "recording_attach",
    "recording_track_import",
    "recording_export",
    "recording_files",
    "recording_hold",
    "recording_release",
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
    "plan_suite",
    "plan_list",
    "plan_status",
    "plan_runs",
    "plan_cancel",
    "record_calls",
    // Pools hold simulators and emulators only; the pool runner names no physical device (#3435).
    "pools",
    "pool_run",
    "pool_set",
    "pool_drain",
    "pool_delete",
    "prototype_export",
    "prototype_run",
    "prototype_stamp",
    // Reads clip files on the host; no device (#3605).
    "demo_list",
    "demo_render",
    "requirement_resolve",
    "session_open",
    "session_close",
    "session_heartbeat",
    "session_token",
    "device_incidents",
    "session_status",
    "session_watch",
    "sessions",
    "a11y_tree",
    "a11y_element",
    "a11y_audit",
    "tap",
    "pointer",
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
    "apk_check",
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
    "push_readiness",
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
    "setprop",
    "wear",
    "settings",
    "content",
    "seed",
    "system",
    "clock",
    "ime",
    "connectivity",
    "jobs",
    "alarms",
    "media_session",
    "push_file",
    "pull_file",
    "display_profile",
    "screen_lock",
    "ctrlproxy",
    "haptics",
    "keystore",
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
    "hang_watch",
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
    "wait_for",
    "set_ui_state",
    "notification",
    "nav_graph",
    "navigate_to",
    "explore",
    "fold_stress",
    "share_sheet",
    "foreground",
    "wake_and_unlock",
    "keyboard",
    "ime_action",
    "focus_navigate",
    "system_alert",
    "system_alert_policy",
    "db_list",
    "db_tables",
    "db_query",
    "db_exec",
    "crash_reports",
    "failures_watch",
    "logs_watch",
    "stand_ins",
    "info",
    "network_state",
    "network_flows",
    "network_stats",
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
    "integrity",
    "manufacturer_profile",
    "app_ops",
    "notification_policy",
    "notifications",
    "notifications_watch",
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
    "audio_synthesize",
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

/// The iOS methods that can't run on a physical iPhone, with the reason.
pub(crate) const IOS_UNSUPPORTED: &[(&str, &str)] = &[
    ("runtimes", NEEDS_CORESIMULATOR),
    ("runtimes_partial", NEEDS_CORESIMULATOR),
    ("device_types", NEEDS_CORESIMULATOR),
    ("create", NEEDS_CORESIMULATOR),
    ("delete", NEEDS_CORESIMULATOR),
    ("boot", NEEDS_CORESIMULATOR),
    ("boot_many", NEEDS_CORESIMULATOR),
    ("park", NEEDS_CORESIMULATOR),
    ("unpark", NEEDS_CORESIMULATOR),
    ("admission_check", NEEDS_CORESIMULATOR),
    ("clone", NEEDS_CORESIMULATOR),
    ("golden_ensure", NEEDS_CORESIMULATOR),
    ("golden_list", NEEDS_CORESIMULATOR),
    ("rename", NEEDS_CORESIMULATOR),
    ("relocate", NEEDS_CORESIMULATOR),
    ("export", NEEDS_CORESIMULATOR),
    ("import", NEEDS_CORESIMULATOR),
    ("shutdown", NEEDS_CORESIMULATOR),
    ("erase", NEEDS_CORESIMULATOR),
    ("reset", NEEDS_CORESIMULATOR),
    ("device_snapshot", NEEDS_CORESIMULATOR),
    ("host_app_push", HOST_APP_VIRTUAL),
    ("app_export", NEEDS_CORESIMULATOR),
    ("app_import", NEEDS_CORESIMULATOR),
    ("frames", NEEDS_SIM_DISPLAY),
    ("frame_stats", NEEDS_SIM_DISPLAY),
    ("signposts", NEEDS_SIM_PROCESS),
    ("trace_start", NEEDS_SIM_PROCESS),
    ("trace_stop", NEEDS_SIM_PROCESS),
    ("trace", NEEDS_SIM_PROCESS),
    ("traces", NEEDS_SIM_PROCESS),
    ("stream_start", NEEDS_SIM_DISPLAY),
    ("stream_status", NEEDS_SIM_DISPLAY),
    ("stream_stop", NEEDS_SIM_DISPLAY),
    ("streams", NEEDS_SIM_DISPLAY),
    ("record_start", NEEDS_SIM_DISPLAY),
    ("record_stop", NEEDS_SIM_DISPLAY),
    ("record_status", NEEDS_SIM_DISPLAY),
    ("record_mark", NEEDS_SIM_DISPLAY),
    ("record_track_append", NEEDS_SIM_DISPLAY),
    ("record_ring", NEEDS_SIM_DISPLAY),
    ("record_save", NEEDS_SIM_DISPLAY),
    ("wait_idle", NEEDS_SIM_DISPLAY),
    ("settle", NEEDS_SIM_DISPLAY),
    ("highlight", NEEDS_SIM_DISPLAY),
    ("pinch", NEEDS_SIM_DISPLAY),
    ("multi_touch", NEEDS_SIM_DISPLAY),
    ("screen_reader_nav", NEEDS_SIM_DISPLAY),
    ("drag_path", NEEDS_SIM_DISPLAY),
    ("drag_and_drop", NEEDS_SIM_DISPLAY),
    ("touch", NEEDS_SIM_DISPLAY),
    ("pointer", NEEDS_SIM_DISPLAY),
    ("remote_swipe", NEEDS_SIM_DISPLAY),
    ("watch_gesture", NEEDS_SIM_DISPLAY),
    ("stylus", NEEDS_SIM_DISPLAY),
    ("rotary", NEEDS_SIM_DISPLAY),
    ("fold", NEEDS_SIM_DISPLAY),
    ("shake", NEEDS_SIM_DISPLAY),
    ("siri", NEEDS_SIM_DISPLAY),
    ("dynamic_island", NEEDS_SIM_DISPLAY),
    ("backlight", NEEDS_SIM_DISPLAY),
    ("carplay", NEEDS_SIM_DISPLAY),
    ("external_display", NEEDS_SIM_DISPLAY),
    ("vision", NEEDS_SIM_DISPLAY),
    ("repair_input", NEEDS_SIM_DISPLAY),
    ("rotate", NEEDS_SIM_DISPLAY),
    ("exec", NEEDS_SIM_PROCESS),
    ("connections", NEEDS_SIM_PROCESS),
    ("traffic", NEEDS_SIM_PROCESS),
    ("mem_leaks", NEEDS_SIM_PROCESS),
    ("mem_heap", NEEDS_SIM_PROCESS),
    ("mem_vmmap", NEEDS_SIM_PROCESS),
    ("mem_history", NEEDS_SIM_PROCESS),
    ("memory_sample", NEEDS_SIM_PROCESS),
    ("hang_watch", NEEDS_SIM_PROCESS),
    ("logs_watch", NEEDS_SIM_PROCESS),
    ("failures_watch", "it follows the crash reports this Mac writes for its simulators, and a physical iPhone keeps its own"),
    ("ui_updates", NEEDS_SIM_PROCESS),
    ("audio_state", NEEDS_SIM_PROCESS),
    ("audio_volume", NEEDS_SIM_PROCESS),
    ("audio_route", NEEDS_SIM_PROCESS),
    ("audio_capture_start", NEEDS_SIM_PROCESS),
    ("audio_capture_stop", NEEDS_SIM_PROCESS),
    ("audio_mute", NEEDS_SIM_PROCESS),
    ("mic_source", NEEDS_SIM_PROCESS),
    ("audio_wait", NEEDS_SIM_PROCESS),
    ("camera_sources", NEEDS_SIM_PROCESS),
    ("camera_link", NEEDS_SIM_PROCESS),
    ("camera_unlink", NEEDS_SIM_PROCESS),
    ("camera_links", NEEDS_SIM_PROCESS),
    ("network_shape", NEEDS_SHAPER),
    ("network_env", NEEDS_SHAPER),
    ("network_state", NEEDS_SHAPER),
    ("network_flows", NEEDS_SHAPER),
    ("network_stats", NEEDS_SHAPER),
    ("network_mock", NEEDS_SHAPER),
    ("network_mocks", NEEDS_SHAPER),
    ("network_breakpoints", NEEDS_SHAPER),
    ("network_paused", NEEDS_SHAPER),
    ("network_release", NEEDS_SHAPER),
    ("network_har", NEEDS_SHAPER),
    ("network_replay", NEEDS_SHAPER),
    ("network_inspect", NEEDS_SHAPER),
    ("network_clear", NEEDS_SHAPER),
    ("location", NEEDS_SIMCTL_OVERRIDE),
    ("location_route", NEEDS_SIMCTL_OVERRIDE),
    ("privacy", NEEDS_SIMCTL_OVERRIDE),
    ("push", NEEDS_SIMCTL_OVERRIDE),
    ("push_readiness", NEEDS_SIM_FILES),
    ("notification_post", NEEDS_SIMCTL_OVERRIDE),
    ("status_bar", NEEDS_SIMCTL_OVERRIDE),
    ("clear_status_bar", NEEDS_SIMCTL_OVERRIDE),
    ("content_size", NEEDS_SIMCTL_OVERRIDE),
    ("locale", NEEDS_SIMCTL_OVERRIDE),
    ("add_media", NEEDS_SIMCTL_OVERRIDE),
    ("increase_contrast", NEEDS_SIMCTL_OVERRIDE),
    ("accessibility", NEEDS_SIMCTL_OVERRIDE),
    ("accessibility_reset", NEEDS_SIMCTL_OVERRIDE),
    ("appearance", NEEDS_SIMCTL_OVERRIDE),
    ("screen_awake", NEEDS_SIMCTL_OVERRIDE),
    ("memory_warning", NEEDS_SIMCTL_OVERRIDE),
    ("notify", NEEDS_SIMCTL_OVERRIDE),
    ("app_links", NEEDS_SIMCTL_OVERRIDE),
    ("biometric", NEEDS_SIMCTL_OVERRIDE),
    ("clipboard_get", NEEDS_SIMCTL_OVERRIDE),
    ("clipboard_set", NEEDS_SIMCTL_OVERRIDE),
    ("ca_debug", NEEDS_SIMCTL_OVERRIDE),
    ("ca_debug_state", NEEDS_SIMCTL_OVERRIDE),
    ("reset_keychain", NEEDS_SIMCTL_OVERRIDE),
    ("device_diagnose", NEEDS_SIM_PROCESS),
    ("keychain_items", NEEDS_SIM_PROCESS),
    ("defaults_read", NEEDS_SIMCTL_OVERRIDE),
    ("defaults_write", NEEDS_SIMCTL_OVERRIDE),
    ("hardware_keyboard", NEEDS_SIMCTL_OVERRIDE),
    ("keyboard_layout", NEEDS_SIMCTL_OVERRIDE),
    ("keyboard_language", NEEDS_SIMCTL_OVERRIDE),
    ("inspect_ca", NEEDS_SIMCTL_OVERRIDE),
    ("certs", NEEDS_SIMCTL_OVERRIDE),
    ("cert_install", NEEDS_SIMCTL_OVERRIDE),
    ("cert_remove", NEEDS_SIMCTL_OVERRIDE),
    ("ctrlproxy", NEEDS_SIMCTL_OVERRIDE),
    ("prototype_launch", NEEDS_SIMCTL_OVERRIDE),
    ("prototype", NEEDS_SIMCTL_OVERRIDE),
];

/// The other methods that reach iOS: `devicectl`, the runner or the host alone covers them on an iPhone.
pub(crate) const IOS_SUPPORTED: &[&str] = &[
    "help",
    "identity",
    "host",
    "doctor",
    "devtools",
    "devices_usage",
    "form_factors",
    "devices",
    "devices_partial",
    "tooling_inventory",
    "tooling_check",
    "tooling_stage",
    "tooling_apply",
    "tooling_cleanup",
    "storage",
    "reclaim",
    "storage_mark",
    "tooling_setup_plan",
    "tooling_xcode",
    "tooling_setup",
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
    "ready",
    "farm_ceiling",
    "shutdown_all",
    "device_lease",
    "profile",
    "device_resources",
    "link",
    "unlink",
    "links",
    "link_status",
    "perf_series",
    "perf_watch",
    "perf_metrics",
    "perf_records",
    "perf_record",
    "perf_record_open",
    "perf_record_delete",
    "perf_record_query",
    "perf_record_compare",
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
    "recordings",
    "recording",
    "recording_events",
    "recording_frame",
    "recording_motion",
    "recording_attach",
    "recording_track_import",
    "recording_export",
    "recording_files",
    "recording_hold",
    "recording_release",
    "recording_delete",
    "contrast_check",
    "screenshot_compare",
    "screen_compare",
    "gym_check",
    "plan_run",
    "plan_suite",
    "plan_list",
    "plan_status",
    "plan_runs",
    "plan_cancel",
    "record_calls",
    "sdk_capabilities",
    "sdk_request",
    "pools",
    "pool_run",
    "pool_set",
    "pool_drain",
    "pool_delete",
    "prototype_export",
    "prototype_run",
    // Reads clip files on the host; no device (#3605).
    "demo_list",
    "host_app",
    "host_app_setup",
    "build_app",
    "demo_render",
    "requirement_resolve",
    "session_open",
    "session_close",
    "session_heartbeat",
    "session_token",
    "device_incidents",
    "session_status",
    "session_watch",
    "sessions",
    "a11y_tree",
    "a11y_element",
    "a11y_audit",
    "tap",
    "swipe",
    "scroll",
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
    "add_files",
    "logs",
    "processes",
    "kill",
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
    "wait_for",
    "set_ui_state",
    "notification",
    "notifications",
    "notifications_watch",
    "nav_graph",
    "navigate_to",
    "explore",
    "fold_stress",
    "share_sheet",
    "foreground",
    "wake_and_unlock",
    "keyboard",
    "ime_action",
    "focus_navigate",
    "system_alert",
    "system_alert_policy",
    "db_list",
    "db_tables",
    "db_query",
    "db_exec",
    "crash_reports",
    "info",
    "audio_transcribe",
    "audio_synthesize",
    "environment",
    "device_finish",
    "select",
];

/// How `method` fares on a physical iPhone; `None` for a method iOS devices don't have.
pub fn physical_ios(method: &str) -> Option<Physical> {
    if let Some((_, why)) = IOS_UNSUPPORTED.iter().find(|(m, _)| *m == method) {
        return Some(Physical::Unsupported(why));
    }
    IOS_SUPPORTED.contains(&method).then_some(Physical::Supported)
}

fn support_json(support: Physical) -> Value {
    match support {
        Physical::Supported => json!({"supported": true}),
        Physical::Unsupported(why) => json!({"supported": false, "reason": why}),
    }
}

/// `help`'s `physical_ios` entry, the iOS counterpart of [`help`]; absent where the method doesn't reach iOS.
pub(crate) fn help_ios(method: &str) -> Option<Value> {
    physical_ios(method).map(support_json)
}

/// `help`'s `physical` entry: `{supported: true}` or `{supported: false, reason}`; absent where the
/// method doesn't reach Android.
pub(crate) fn help(method: &str) -> Option<Value> {
    physical(method).map(support_json)
}

/// docs/api.md's cell: `yes`, `no: <reason>`, or empty for a method Android doesn't have.
pub fn cell(method: &str) -> String {
    match physical(method) {
        None => String::new(),
        Some(Physical::Supported) => "yes".into(),
        Some(Physical::Unsupported(why)) => format!("no: {why}"),
    }
}

/// Refuses an unsupported method called on a physical device, Android or iOS. Only methods that
/// can't run there look the device up, so every other call costs nothing.
pub(crate) fn refuse(s: &mut Session, method: &str, p: &Value) -> Result<(), String> {
    if p.get("device").is_none() {
        return Ok(());
    }
    let reaches = platforms(method);
    let android = match physical(method) {
        Some(Physical::Unsupported(why)) if reaches.contains(&Platform::Android) => Some(why),
        _ => None,
    };
    let ios = match physical_ios(method) {
        Some(Physical::Unsupported(why)) if reaches.contains(&Platform::Ios) => Some(why),
        _ => None,
    };
    if android.is_none() && ios.is_none() {
        return Ok(());
    }
    let name = str_param(p, "device").unwrap_or("booted");
    let refused = |why: &str| Err(format!("unsupported: `{method}` isn't available on the physical device `{name}`: {why}"));
    // A device that doesn't resolve is the method's own error to report.
    #[cfg(test)]
    {
        if let Some(why) = ios
            && s.fake_physical_ios.iter().any(|u| u == name)
        {
            return refused(why);
        }
        if let Some(why) = android
            && s.fake_physical.iter().any(|u| u == name)
        {
            return refused(why);
        }
    }
    match resolve(s, p) {
        Ok((Platform::Android, udid)) if android.is_some_and(|_| is_physical(s, &udid)) => refused(android.unwrap_or_default()),
        Ok((Platform::Ios, udid)) if ios.is_some_and(|_| is_physical_ios(s, &udid)) => refused(ios.unwrap_or_default()),
        _ => Ok(()),
    }
}

fn is_physical(s: &mut Session, udid: &str) -> bool {
    #[cfg(test)]
    if s.fake_physical.iter().any(|u| u == udid) {
        return true;
    }
    s.android.backend().device(udid).is_ok_and(|d| d.info.physical)
}

/// No iOS backend lists a physical iPhone yet (#2426), so only the test hook says so.
fn is_physical_ios(_s: &mut Session, _udid: &str) -> bool {
    #[cfg(test)]
    if _s.fake_physical_ios.iter().any(|u| u == _udid) {
        return true;
    }
    false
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
        let table = crate::call_method(&mut Session::default(), "help", &json!({"full": true})).expect("help");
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

    #[test]
    fn every_ios_method_declares_physical_support() {
        let missing: Vec<&str> =
            METHODS.iter().map(|(m, ..)| *m).filter(|m| platforms(m).contains(&Platform::Ios) && physical_ios(m).is_none()).collect();
        assert!(missing.is_empty(), "declare physical support (IOS_SUPPORTED or IOS_UNSUPPORTED in physical.rs) for: {missing:?}");
    }

    #[test]
    fn ios_declarations_name_real_ios_methods_once() {
        let mut seen = std::collections::HashSet::new();
        for m in IOS_UNSUPPORTED.iter().map(|(m, _)| m).chain(IOS_SUPPORTED) {
            assert!(seen.insert(*m), "`{m}` is declared twice");
            assert!(METHODS.iter().any(|(name, ..)| name == m), "`{m}` is not a method");
            assert!(platforms(m).contains(&Platform::Ios), "`{m}` doesn't reach iOS");
        }
        assert!(IOS_UNSUPPORTED.iter().all(|(_, why)| !why.is_empty()));
    }

    #[test]
    fn a_physical_iphone_refuses_boot_but_not_install() {
        let mut s = Session::default();
        s.fake_physical_ios.push("my-iphone".into());
        let err = crate::call_method(&mut s, "boot", &json!({"device": "my-iphone"})).expect_err("refused");
        assert!(err.starts_with("unsupported: `boot` isn't available on the physical device `my-iphone`: "), "{err}");
        assert!(err.contains(NEEDS_CORESIMULATOR), "{err}");
        assert_eq!(refuse(&mut s, "install", &json!({"device": "my-iphone"})), Ok(()));
        // Neighboring behavior: another device isn't refused, and an iPhone isn't an Android device.
        assert_eq!(refuse(&mut s, "boot", &json!({"device": "other"})), Ok(()));
        assert_eq!(refuse(&mut s, "console", &json!({"device": "my-iphone"})), Ok(()));
    }

    #[test]
    fn help_carries_physical_ios_beside_physical() {
        let table = crate::call_method(&mut Session::default(), "help", &json!({"full": true})).expect("help");
        let rows = table.as_array().expect("rows");
        let find = |m: &str| rows.iter().find(|r| r["method"] == m).expect("row").clone();
        let boot = find("boot");
        assert_eq!(boot["physical_ios"]["supported"], json!(false));
        assert!(boot["physical_ios"]["reason"].as_str().is_some_and(|r| !r.is_empty()));
        assert_eq!(boot["physical"]["supported"], json!(false));
        assert_eq!(find("install")["physical_ios"], json!({"supported": true}));
        for row in rows {
            let on_ios = row["platforms"].as_array().expect("platforms").contains(&json!("ios"));
            assert_eq!(row.get("physical_ios").is_some(), on_ios, "{}", row["method"]);
        }
    }

    /// Methods whose help text names emu only as an optional faster path, an extra, or a host check;
    /// each works on a physical device through adb or on the host alone.
    const EMU_MENTIONED_ONLY_AS_OPTIONAL: &[&str] = &[
        // Host-side: report on this machine and its devices.
        "doctor",
        "devtools",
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
