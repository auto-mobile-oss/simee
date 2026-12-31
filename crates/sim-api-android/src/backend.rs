//! The two-backend declarations (#2428) of the Android methods whose code is in this crate, and the
//! [`run`] they call. `simee-api`'s `backend.rs` has the other methods' rows and reads these too.

use serde_json::Value;
use sim_core::backend::{Declared, Support};
use sim_core::platform::Platform;

pub use sim_api_base::parity::parity_ignored;

/// (method, native path, stock path, whether it may change the device), all on Android. The last is
/// the catalog's effect, which this crate can't see: a test in `simee-api` checks the two agree.
pub const DECLARED: &[(&str, Support, Support, bool)] = &[
    ("device_resources", Support::Since(30), Support::All, true),
    // `push_readiness` (#5631). Android: `app_ops`' two paths, for `dumpsys package`, `notification` and
    // `activity service`. iOS: `app_info`'s two ways to the bundle and `logs`' two to the device's log.
    ("push_readiness", Support::Since(30), Support::All, false),
    // `connectivity` (#2445). Native: simee's own adb client to adbd (no `adb` binary or server;
    // devices simee's emu runs). Stock: the `adb` binary. Both run `svc`, `cmd connectivity` and
    // `cmd location` in the guest and read the same settings back.
    ("connectivity", Support::All, Support::All, true),
    // `jobs` and `alarms` (#2513). Stock: `dumpsys jobscheduler`, `dumpsys alarm` and `cmd
    // jobscheduler run` over adb. Native, the app_process server's JobScheduler and AlarmManager
    // reads, is missing.
    // `media_session` (#2520): `dumpsys media_session` and `cmd media_session dispatch`, over simee's own adb client or the `adb` binary.
    ("media_session", Support::All, Support::All, true),
    ("jobs", Support::Missing, Support::All, true),
    ("alarms", Support::Missing, Support::All, false),
    // `push_file` and `pull_file` (#2475). Native: simee's own adb client's sync push and pull, and
    // `pm path` through its shell (no `adb` binary or server; devices simee's emu runs). Stock: `adb
    // push`, `adb pull` and `adb shell` through the binary.
    ("push_file", Support::All, Support::All, true),
    ("pull_file", Support::All, Support::All, true),
    // `display_profile` (#2484). Stock: `cmd overlay`, `setprop` and `getprop` over the `adb` binary.
    // Native, the same over the guest channel, is missing.
    ("display_profile", Support::Missing, Support::All, true),
    // `screen_lock` (#2473). `locksettings set-pin|set-password|clear`: native over simee's own adb
    // client (no `adb` binary or server), stock through the `adb` binary. The `LockSettings`
    // binder calls are not built.
    ("screen_lock", Support::All, Support::All, true),
    // `haptics` (#2954). Both run the guest's `date` and `dumpsys vibrator_manager` (API 30:
    // `dumpsys vibrator`): native over simee's own adb client, stock over the `adb` binary.
    ("haptics", Support::All, Support::All, true),
    // `keystore` (#2517). list and reset run the guest's `keystore_cli_v2` as the app's uid: native over
    // simee's own adb client, stock over the `adb` binary. attestation is native only (CtrlProxy's
    // WebSocket over an `adb forward`): no stock tool exports a chain, so `backend: stock` is `unsupported`.
    ("keystore", Support::All, Support::All, true),
    // `wake_and_unlock` (#2450). Android: native over simee's own adb client (no `adb` binary or
    // server; devices simee's emu runs), stock through the `adb` binary; both run `input keyevent
    // KEYCODE_WAKEUP`, `wm dismiss-keyguard` and `input text`. iOS: native is the HID (Home, a
    // swipe up from the bottom edge) with SpringBoard's lock state through CoreSimulator; the stock
    // tools have no input (`simctl` sends no button or touch), so stock is missing.
    ("wake_and_unlock", Support::All, Support::All, true),
    // `app_ops` and `notification_policy` (#2472). Native: simee's guest agent (the settings
    // agent, an app_process server) running the appops, notification and package services' own
    // shell commands and dumps through their binders, and the settings provider's reads, as
    // shell, from API 30, the agent's floor. Stock: `appops`, `cmd notification`, `pm`, `dumpsys`
    // and `settings` over adb. Both read the same output the same way.
    ("app_ops", Support::Since(30), Support::All, true),
    ("notification_policy", Support::Since(30), Support::All, true),
    // `notifications` and `notification_post` (#2471) on Android: the same guest agent and `adb`
    // paths, `dumpsys notification --noredact` read the same way and `cmd notification post`.
    // iOS's `notifications` reads Notification Center by `observe`, and `notification` acts on
    // either by `observe`, `act` and simee's input. iOS's `notification_post` is a push, by `push`'s
    // two paths. On Android a channel and buttons are native only: `cmd` has no option for them.
    ("notifications", Support::Since(30), Support::All, false),
    // What the same list gained and lost after a cursor (#5630).
    ("notifications_watch", Support::Since(30), Support::All, false),
    ("notification_post", Support::Since(30), Support::All, true),
    // `logs` with `backend`, `buffer`, `since` or `clear` (#2477). Android: native is simee's
    // guest agent reading logd's `logdr` socket and clearing through `logd` (no `logcat`), from
    // API 30, the agent's floor; stock is `adb logcat -d -b ..` and `logcat -c`. iOS: native is
    // `log show` spawned through CoreSimulator; stock is `xcrun simctl spawn <udid> log show`.
    ("logs", Support::Since(30), Support::All, false),
    // `stand_ins` (#5473) reads the same log by the same two paths.
    ("stand_ins", Support::Since(30), Support::All, false),
    // `locale` (#5160). Native: simee's guest agent hands the framework the languages, or its own again for
    // right-to-left (`updatePersistentConfiguration`, what Settings calls), and open apps keep running. Stock: adb's
    // `settings` and `am restart`, which stops every app. The other settings are adb's commands, by stock only.
    // iOS has one path and refuses `backend`.
    ("locale", Support::Since(30), Support::All, true),
    // `car_prepare` (#3354) installs the splits it picked through `install`'s two paths.
    ("car_prepare", Support::All, Support::All, true),
    // `ctrlproxy` on Android (#3324): CtrlProxy's APK and accessibility service. Both paths are adb's
    // `install -r`, `settings` and `dumpsys`: native over simee's own adb client (a device simee's emu
    // runs), stock through the `adb` binary. The status probe's port forward is the binary's on both.
    ("ctrlproxy", Support::All, Support::All, true),
];

/// The methods whose Android route here is one path, though iOS declares two.
pub const BYPASSED: [&str; 4] = ["add_media", "clipboard_get", "clipboard_set", "shake"];

/// `simee-api`'s `refuse_on_bypass` for the [`BYPASSED`] methods: a caller who asked for a path is
/// never answered by another one silently.
pub fn refuse_on_bypass(method: &str, p: &Value, why: &str) -> Result<(), String> {
    match p.get("backend").filter(|v| !v.is_null()) {
        Some(_) if BYPASSED.contains(&method) => Err(format!("`{method}` {why} has one path and takes no `backend`")),
        _ => Ok(()),
    }
}

/// Runs `method` by the `backend` its parameters ask for (`sim_api_core::backend::run`). A method
/// with no row runs native only and counts as mutating.
#[allow(clippy::type_complexity)]
pub fn run<C, N, S>(
    method: &str,
    platform: Platform,
    p: &Value,
    ctx: &mut C,
    os: impl FnOnce(&mut C) -> Option<u32>,
    native: (impl FnOnce(&mut C) -> Result<N, String>, impl FnOnce(&mut C, N) -> Result<Value, String>),
    stock: (impl FnOnce(&mut C) -> Result<S, String>, impl FnOnce(&mut C, S) -> Result<Value, String>),
) -> Result<Value, String> {
    let row = DECLARED.iter().find(|(m, ..)| *m == method && platform == Platform::Android);
    let declared =
        row.map_or(Declared { native: Support::All, stock: Support::Missing, mutating: true }, |&(_, native, stock, mutating)| Declared {
            native,
            stock,
            mutating,
        });
    sim_api_core::backend::run(method, platform, &declared, p, ctx, os, native, stock)
}
