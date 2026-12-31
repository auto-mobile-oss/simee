//! Tests of `simee-api-engine` that call through the table, so they run above it (#2633).

mod add_files_file;
#[cfg(unix)]
mod android;
#[cfg(unix)]
mod android_files;
mod android_mem_file;
#[cfg(unix)]
mod android_net;
#[cfg(unix)]
mod android_notify;
mod android_park;
#[cfg(unix)]
mod android_state;
mod apk_check;
mod app_bundle;
mod awake;
mod backend;
mod catalog;
#[cfg(unix)]
mod certs;
mod db_file;
mod doctor;
mod failure;
#[cfg(unix)]
mod forward;
mod forward_handshake;
#[cfg(unix)]
mod frames;
mod highlight;
mod host_test_file;
mod inspect;
#[cfg(target_os = "macos")]
mod ios;
#[cfg(target_os = "macos")]
mod ios_ctrlproxy;
#[cfg(target_os = "macos")]
mod ios_keychain;
#[cfg(target_os = "macos")]
mod ios_shake;
#[cfg(target_os = "macos")]
mod ios_siri;
#[cfg(unix)]
mod journal;
mod lease;
mod links;
#[cfg(unix)]
mod lower_memory;
mod node_text_file;
mod observe_file;
mod recommend;
mod refuse_early;
mod sdk_events_file;
mod system_alert_file;
mod system_alert_policy;
mod tooling_host_os;
#[cfg(unix)]
mod undo;
mod act_around_file;
mod compare_file;
