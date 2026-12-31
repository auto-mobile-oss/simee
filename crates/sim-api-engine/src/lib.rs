//! The drivers below `simee-api`'s method table (#2633): the iOS and Android backends, the
//! device leases, `observe` and everything they use. `simee-api` registers its table with
//! [`table`] and re-exports each module.

// The Android modules below this crate, under their old paths.
pub use sim_api_android::{
    android_app_ops, android_app_state, android_audio_event, android_background, android_car, android_car_prepare, android_clipboard,
    android_compat, android_connectivity, android_content, android_controls, android_crash, android_ctrlproxy, android_display_profile,
    android_fault, android_hang, android_haptics, android_ime, android_intent, android_keystore, android_locale, android_logs,
    android_media, android_media_session, android_method_trace, android_motion, android_push_readiness, android_resources,
    android_screen_lock, android_settings, android_settings_provider, android_stand_ins, android_system, android_transfer, android_users,
    android_vm_profile, android_wake_unlock, integrity,
};
// The modules of `simee-api-base`, below this crate (#2633), under their old paths.
// Only the iOS backend waits on the mark.
#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]
pub use sim_api_base::pointer_mark;
// Off macOS only tests name it.
#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]
pub use sim_api_base::ios_hang;
pub use sim_api_base::{
    a11y, a11y_audit, app_state, audio_permission, build_app, call_spans, call_trace, contrast, device_queue, devtools, drives, ime_typing,
    in_set, install_guard, ios_failures, ios_logs, ios_memory, manufacturer_profile, mcp_front, memtools, mic_source, places, shrink,
    startup, swipe_edge, synthesize, ui_symbols, wear, work_dir,
};
pub use sim_api_base::{host_codecs, sdk_arm_ios, sdk_host, settle};
pub use sim_api_camera as camera;
// Host tooling and storage, below the table (#3425).
pub use sim_api_tooling::tooling::stores_runtime;
pub use sim_api_tooling::{storage, tooling};
// Only the iOS backend injects it; the injection is tested on every host.
pub use sim_api_core::bounded;
pub use sim_api_core::browser;
pub use sim_api_core::launchd_env;
pub use sim_api_core::params;
pub use sim_api_core::procgroup;
pub use sim_api_core::progress;
// Streams, below the table (#1656).
pub use sim_api_camera::device::source_kind;
pub use sim_api_core::transport;
#[cfg(unix)]
pub use sim_api_core::transport::hung_up;
pub use sim_api_stream as stream;

pub mod act_around;
pub mod add_files;
pub mod android;
pub mod android_displays;
pub mod android_files;
pub mod android_fingerprint;
pub mod android_mem;
pub mod android_net;
pub mod android_notify;
pub mod android_park;
pub mod android_state;
pub mod android_ui_updates;
pub mod apk_check;
pub mod app_bundle;
pub mod app_info;
pub mod app_list;
// The in-app shim (#2948): only the iOS backend launches with it; its environment is tested everywhere.
pub mod app_shim;
pub mod awake;
pub mod backend;
pub mod ble_peripheral;
pub mod by_selector;
pub mod camera_host;
pub mod carplay_shim;
pub mod catalog;
pub mod certs;
pub mod compare;
pub mod containers;
pub mod content_seed;
pub mod db;
pub mod device_reset;
pub mod device_snapshot;
pub mod doctor;
#[cfg(target_os = "macos")]
pub mod duo;
pub mod failure;
pub mod focus_navigate;
pub mod forward;
pub mod frames;
pub mod highlight;
pub mod host;
pub mod host_app;
pub mod host_app_ios;
pub mod host_test;
pub mod icon_drag_shim;
pub mod idle;
pub mod inspect;
pub mod install_check;
#[cfg(target_os = "macos")]
pub mod ios;
#[cfg(not(target_os = "macos"))]
#[path = "ios_unavailable.rs"]
pub mod ios;
pub mod lease;
pub mod left;
pub mod prototype;
pub mod prototype_export;
pub mod prototype_stamp;
pub mod push_host;
pub mod reader_press;
pub mod recommend;
pub mod sdk_request;
pub mod session;
pub mod share_sheet;
pub mod talkback_stock;
pub mod ui_state;
pub mod wait_for;
// `app_links` on iOS (#3052): swcd's database; only the macOS glue calls it outside tests.
pub mod ios_links;
pub mod journal;
pub mod journal_facets;
pub mod keyboard;
#[cfg(target_os = "macos")]
pub mod launchctl_helper;
// The helper's slot logic; only the macOS glue calls it outside tests.
pub mod launchctl_slot;
pub mod links;
pub mod lower_memory;
pub mod mem_artifacts;
pub mod perf_query;
pub mod perf_watch;
// `act`'s iOS text edits: only macOS's `ios/text.rs` runs them; their tests run everywhere.
pub mod app_series;
pub mod device_sampler;
pub mod node_text;
pub mod notification;
pub mod observe;
pub mod observe_handoff;
#[cfg(target_os = "macos")]
pub mod observe_ios;
pub mod park;
pub mod part_of_screen;
pub mod perf;
pub mod prefs;
pub mod record;
pub mod refuse_early;
pub mod relocate;
pub mod screen_reader_nav;
pub mod sdk_events;
// `signposts` (#3305): the iOS backend starts them; the sessions and their tests build on every host.
pub mod shutdown;
pub mod signposts;
// A stock tool's stream child (`simctl spawn .. log stream`), reaped: only macOS's iOS backend runs one.
#[cfg(unix)]
pub mod stock_stream;
pub mod stream_host;
pub mod system_alert;
pub mod system_alert_ios;
pub mod system_alert_policy;
pub mod tasks;
pub mod tooling_host;
pub mod touch_latency;
pub mod trace;
// The iOS navigation reader (#4086): only the iOS backend launches with it; its report reads everywhere.
pub mod nav_reader;
pub mod navigation;
pub mod ui_trace;
pub mod ui_uikit;
pub mod undo;
// Only the iOS backend measures; the files and the runner are tested on every host.
pub mod table;
pub mod xctrace;
// The table under the name the drivers call it by.
pub use android_logs::end_all as end_android_log_streams;
pub use forward::HANDSHAKE_TIMEOUT;
pub use host::*;
pub use session::Session;
pub use sim_api_core::progress::{CallHooks, Progress, call_canceled, call_progress, call_step, with_call_hooks, with_client_hooks};
use table as methods;

/// Set by [`use_real_host`].
#[cfg(feature = "testing")]
static REAL_HOST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether this process's drivers stand in for the host: a private state directory, lease table
/// and Android backend, never the user's. A build with the `testing` feature starts that way, so a
/// test is private without asking; a shipped build never is.
pub fn under_test() -> bool {
    #[cfg(feature = "testing")]
    return cfg!(test) || !REAL_HOST.load(std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "testing"))]
    return cfg!(test);
}

/// A program's `main` says it drives the real host. Cargo builds a package's binaries with the
/// features its tests ask for, so the `simee` an integration test runs has `testing` on (#2633).
/// Without that feature this does nothing.
pub fn use_real_host() {
    #[cfg(feature = "testing")]
    REAL_HOST.store(true, std::sync::atomic::Ordering::Relaxed);
}
/// `ios.rs`, which a test of the table reads for what each arm takes.
#[cfg(any(test, feature = "testing"))]
pub const IOS_DISPATCH_SOURCE: &str = include_str!("ios.rs");
/// `add_files.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_ADD_FILES_RS: &str = include_str!("add_files.rs");
/// `android.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_ANDROID_RS: &str = include_str!("android.rs");
/// `ble_peripheral.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_BLE_PERIPHERAL_RS: &str = include_str!("ble_peripheral.rs");
/// `content_seed.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_CONTENT_SEED_RS: &str = include_str!("content_seed.rs");
/// `focus_navigate.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_FOCUS_NAVIGATE_RS: &str = include_str!("focus_navigate.rs");
/// `highlight.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_HIGHLIGHT_RS: &str = include_str!("highlight.rs");
/// `host_app_ios.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_HOST_APP_IOS_RS: &str = include_str!("host_app_ios.rs");
/// `host_app.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_HOST_APP_RS: &str = include_str!("host_app.rs");
/// `host_test.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_HOST_TEST_RS: &str = include_str!("host_test.rs");
/// `ios/app_state.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_IOS_APP_STATE_RS: &str = include_str!("ios/app_state.rs");
/// `ios/ctrlproxy.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_IOS_CTRLPROXY_RS: &str = include_str!("ios/ctrlproxy.rs");
/// `ios/keychain.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_IOS_KEYCHAIN_RS: &str = include_str!("ios/keychain.rs");
/// `ios/push_readiness.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_IOS_PUSH_READINESS_RS: &str = include_str!("ios/push_readiness.rs");
/// `ios/ready.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_IOS_READY_RS: &str = include_str!("ios/ready.rs");
/// `ios/relocate.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_IOS_RELOCATE_RS: &str = include_str!("ios/relocate.rs");
/// `ios/resources.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_IOS_RESOURCES_RS: &str = include_str!("ios/resources.rs");
/// `ios.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_IOS_RS: &str = include_str!("ios.rs");
/// `ios/shake.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_IOS_SHAKE_RS: &str = include_str!("ios/shake.rs");
/// `ios/siri.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_IOS_SIRI_RS: &str = include_str!("ios/siri.rs");
/// `ios/stock_apps.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_IOS_STOCK_APPS_RS: &str = include_str!("ios/stock_apps.rs");
/// `ios/stock_lifecycle.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_IOS_STOCK_LIFECYCLE_RS: &str = include_str!("ios/stock_lifecycle.rs");
/// `ios/stock_settings.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_IOS_STOCK_SETTINGS_RS: &str = include_str!("ios/stock_settings.rs");
/// `ios/stock_tools.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_IOS_STOCK_TOOLS_RS: &str = include_str!("ios/stock_tools.rs");
/// `ios/text.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_IOS_TEXT_RS: &str = include_str!("ios/text.rs");
/// `keyboard.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_KEYBOARD_RS: &str = include_str!("keyboard.rs");
/// `observe.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_OBSERVE_RS: &str = include_str!("observe.rs");
/// `prototype.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_PROTOTYPE_RS: &str = include_str!("prototype.rs");
/// `refuse_early_later.txt`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_REFUSE_EARLY_LATER_TXT: &str = include_str!("refuse_early_later.txt");
/// `screen_reader_nav.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_SCREEN_READER_NAV_RS: &str = include_str!("screen_reader_nav.rs");
/// `sdk_events.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_SDK_EVENTS_RS: &str = include_str!("sdk_events.rs");
/// `sdk_request.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_SDK_REQUEST_RS: &str = include_str!("sdk_request.rs");
/// `system_alert_ios.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_SYSTEM_ALERT_IOS_RS: &str = include_str!("system_alert_ios.rs");
/// `system_alert.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_SYSTEM_ALERT_RS: &str = include_str!("system_alert.rs");
/// `trace.rs`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_TRACE_RS: &str = include_str!("trace.rs");
/// `../../sim-core/testdata/display-inventory/app-displays/api36-logical-displays.txt`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_______SIM_CORE_TESTDATA_DISPLAY_INVENTORY_APP_DISPLAYS_API36_LOGICAL_DISPLAYS_TXT: &[u8] =
    include_bytes!("../../sim-core/testdata/display-inventory/app-displays/api36-logical-displays.txt");
/// `../../sim-core/testdata/display-inventory/app-displays/api36-surfaceflinger-displays.txt`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_______SIM_CORE_TESTDATA_DISPLAY_INVENTORY_APP_DISPLAYS_API36_SURFACEFLINGER_DISPLAYS_TXT: &[u8] =
    include_bytes!("../../sim-core/testdata/display-inventory/app-displays/api36-surfaceflinger-displays.txt");
#[cfg(all(test, unix))]
mod android_locale_tests;
/// `../../sim-a11y/testdata/a11y-observe-android-api36.jsonl`, for a test above the table that reads it.
#[cfg(any(test, feature = "testing"))]
pub const SOURCE_______SIM_A11Y_TESTDATA_A11Y_OBSERVE_ANDROID_API36_JSONL: &str =
    include_str!("../../sim-a11y/testdata/a11y-observe-android-api36.jsonl");
