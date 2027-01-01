//! Fakes this module's tests and the table's share.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;

/// A fake simulator service: it records the device set each connection asks for and refuses
/// it, so every method stops at its first connection and nothing reaches the real service.
pub fn fake_service() -> (Opener, Arc<std::sync::Mutex<Vec<Option<String>>>>) {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let record = seen.clone();
    let open: Opener = Arc::new(move |set: Option<&str>| {
        record.lock().expect("seen").push(set.map(str::to_owned));
        Err("the fake simulator service refuses every connection".to_owned())
    });
    (open, seen)
}

/// The in-device jobs simee's own methods reach (launchd labels of the iOS 27.2 runtime's
/// LaunchDaemons and LaunchAngels), by method.
pub const NEEDED_BY_METHODS: &[(&str, &[&str])] = &[
    ("carplay", &["com.apple.carkitd", "com.apple.CarPlayApp", "com.apple.SpringBoard"]),
    ("external_display", &["com.apple.SpringBoard"]),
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
