//! Two backends per device capability (#2428): each method that has both a stock-tool path (adb,
//! `xcrun simctl`, `devicectl`) and simee's native path declares them here, per platform, and runs
//! through [`run`] with its two closures. The `backend` parameter (`auto|native|stock`) picks;
//! the result says which path ran (`backend_used`) and, after a fallback, why (`fallback_reason`).
//! `help` lists each declared method's paths per platform. The rules are `sim_core::backend`'s.

use serde_json::{Value, json};
use sim_core::backend::{Declared, Requested, Support};
use sim_core::platform::Platform;

/// (method, platform, native path, stock path). A method listed here takes
/// `backend?(auto|native|stock)` in [`METHODS`](crate::METHODS) (a test checks both ways) and
/// calls [`run`] on each platform listed (a dispatch test checks every result says which path
/// ran). A path that doesn't exist yet is [`Support::Missing`], which `help` shows, and has an
/// issue for it. Whether the method changes the device isn't written here: it is the catalog's
/// effect ([`mutating`]), the same one the MCP annotations come from.
pub const DECLARED: &[(&str, Platform, Support, Support)] = &[
    // Native: the emulator's console `screenshot` (its renderer's own PNG). Stock: `adb exec-out screencap -p`.
    ("screenshot", Platform::Android, Support::All, Support::All),
    // Native: CoreSimulator's framebuffer. Stock: `xcrun simctl io <udid> screenshot`.
    ("screenshot", Platform::Ios, Support::All, Support::All),
    // Native: simee's settings agent in the guest (#2603), a provider call over its socket, from
    // API 30 (the provider's DELETE_ and LIST_ calls). Stock: `adb shell settings`.
    ("settings", Platform::Android, Support::Since(30), Support::All),
    // `system` and `clock` (#2446, #2661). Native: simee's guest agent (the settings agent), from
    // API 30, the agent's floor: the provider's calls, `set_dnd` and the alarm service's
    // `set-time` through each service's shell command, and the clock read in the guest (the wall
    // clock is set as stock sets it; no emulator console sets a running guest's wall time).
    // Stock: adb's `settings`, `cmd notification set_dnd`, `cmd alarm set-time` and `date`.
    ("system", Platform::Android, Support::Since(30), Support::All),
    ("clock", Platform::Android, Support::Since(30), Support::All),
    // `privacy` (#2470). Android: native (the guest agent's PackageManager calls) isn't built; stock is
    // adb's `pm`, `dumpsys package` and `appops`. iOS: native is CoreSimulator's privacy calls, stock is
    // `simctl privacy` (its own service list); both read back from TCC.db and locationd. Notifications change
    // natively only (simee's in-device tool): `simctl privacy` has no such service.
    ("privacy", Platform::Android, Support::Missing, Support::All),
    ("privacy", Platform::Ios, Support::All, Support::All),
    // `screen_awake` (#2463). Native: simee's guest agent writes the settings, from API 30. Stock:
    // adb's `svc power stayon` and `settings`. iOS has one path (nothing changes) and refuses `backend`.
    ("screen_awake", Platform::Android, Support::Since(30), Support::All),
    // `locale` (#5160). Native: simee's guest agent hands the framework the languages, or its own again for
    // right-to-left (`updatePersistentConfiguration`, what Settings calls), and open apps keep running. Stock: adb's
    // `settings` and `am restart`, which stops every app. The other settings are adb's commands, by stock only.
    // iOS has one path and refuses `backend`.
    ("locale", Platform::Android, Support::Since(30), Support::All),
    // `content` (#2476, #2775). Native: simee's guest agent (the settings agent, an app_process
    // server) calling the provider's IContentProvider as shell, from API 30, the agent's floor.
    // Stock: `adb shell content query|insert|update|delete|call`.
    ("content", Platform::Android, Support::Since(30), Support::All),
    // `seed` (#2512). Its provider calls take `content`'s two paths; a message and a contact's photo are
    // written as root over adb on both, since no provider call may.
    ("seed", Platform::Android, Support::Since(30), Support::All),
    // `device_resources` (#2519). iOS: the device's launchctl through CoreSimulator, or `simctl spawn launchctl`.
    // Android: package, role and settings calls by simee's guest agent (API 30+), or adb's `cmd` and `settings`.
    ("device_resources", Platform::Ios, Support::All, Support::All),
    ("device_resources", Platform::Android, Support::Since(30), Support::All),
    // `ime` (#2438, #2770). Native: simee's guest agent (the settings agent, an app_process
    // server): IInputMethodManager's lists and the input_method service's shell command for the
    // changes, as shell, from API 30, the agent's floor. Stock: adb's `ime` and `settings get
    // secure default_input_method`.
    ("ime", Platform::Android, Support::Since(30), Support::All),
    // `key {android_keycode}` (#2437). Native: emu's keyboard over the console (`event send
    // EV_KEY`), from API 34, whose images map keys through `qwerty2.kl`. Stock: `adb shell input
    // keyevent|keycombination`, which `auto` uses on a stock emulator: its console takes a key and
    // passes none on (#5656).
    ("key", Platform::Android, Support::Since(34), Support::All),
    // `tap`, `swipe` and `button` (#2452). Native: emu's display socket (touch) and console
    // (buttons). Stock: `adb shell input touchscreen tap|swipe` and `input keyevent`. A stock
    // emulator has no display socket and its console passes no key on, so `auto` falls back to stock there.
    ("tap", Platform::Android, Support::All, Support::All),
    ("swipe", Platform::Android, Support::All, Support::All),
    ("button", Platform::Android, Support::All, Support::All),
    // What is in front (#2447). Android: one shell of dumpsys, native over simee's own adb client
    // (devices simee's emu runs), stock over the `adb` binary. iOS: native is observe's helper and SpringBoard's notification
    // states through CoreSimulator; stock is `simctl spawn`'s `notifyutil -g` and `launchctl
    // list`, and the host's `ps -o pri` for the app RunningBoard made focal.
    ("foreground", Platform::Android, Support::All, Support::All),
    ("foreground", Platform::Ios, Support::All, Support::All),
    // `app_info` (#2443, #2643). Native: simee's own adb client to adbd (no `adb` binary or
    // server; devices simee's emu runs). Stock: the `adb` binary. Both read `dumpsys package`,
    // `pm path` and the base APK's signing block (three small `exec-out` ranges).
    // The answer with details (#4770); the ids alone have one path.
    ("apps", Platform::Android, Support::Since(30), Support::All),
    ("apps", Platform::Ios, Support::All, Support::All),
    ("app_info", Platform::Android, Support::All, Support::All),
    // Native: the bundle container found on the host by its metadata, or a system app's bundle in
    // the runtime root by its Info.plist (#3188). Stock: `xcrun simctl get_app_container`. Both
    // read the same bundle.
    ("app_info", Platform::Ios, Support::All, Support::All),
    // `push_readiness` (#5631). Android: `app_ops`' two paths, for `dumpsys package`, `notification` and
    // `activity service`. iOS: `app_info`'s two ways to the bundle and `logs`' two to the device's log.
    ("push_readiness", Platform::Android, Support::Since(30), Support::All),
    ("push_readiness", Platform::Ios, Support::All, Support::All),
    // `tasks` and `window_mode` (#2483). Stock: `dumpsys activity activities`, `am start
    // --windowingMode`, `am task resize` and the WM Shell. Native `tasks`: simee's guest agent
    // asks the activity service for the same dump (from API 30, the agent's floor). Native
    // `window_mode`, ActivityTaskManager's calls from the agent, is missing.
    ("tasks", Platform::Android, Support::Since(30), Support::All),
    ("window_mode", Platform::Android, Support::Missing, Support::All),
    // `users` and `getprop` (#2474). Stock: `pm list users`, `am get-current-user` and `getprop`
    // over the `adb` binary. Native: simee's guest agent's IUserManager and ActivityManager calls
    // from API 30 (the agent's floor), and `getprop` over simee's own adb client (devices simee's
    // emu runs; Java has no call that lists every property).
    ("users", Platform::Android, Support::Since(30), Support::All),
    ("getprop", Platform::Android, Support::All, Support::All),
    // `setprop` (#4779): the guest's `setprop`, over the same two adbs.
    ("setprop", Platform::Android, Support::All, Support::All),
    // `wear` (#2523). Stock: the power keys and `dumpsys power` for ambient, the Wear OS system's
    // `DEBUG_SURFACE` broadcast for tiles, complications and watch faces. Native, the guest agent, is missing.
    ("wear", Platform::Android, Support::Missing, Support::All),
    // A still screen (#2448). Native: emu's count of the frames the guest posts (console `frames`).
    // Stock: the app's `Total frames rendered` (`adb shell dumpsys gfxinfo <package>`). `criterion:
    // jank`'s native path is the guest agent's `gfxinfo` dump (#4556), from API 30. iOS has
    // one path (the display's frame callback) and refuses `backend`.
    ("wait_idle", Platform::Android, Support::All, Support::All),
    // `app_compat` (#2589), from API 30. Native: `cmd activity compat` through simee's own adb
    // client. Stock: `am compat` through the `adb` binary.
    ("app_compat", Platform::Android, Support::Since(30), Support::Since(30)),
    // `connectivity` (#2445). Native: simee's own adb client to adbd (no `adb` binary or server;
    // devices simee's emu runs). Stock: the `adb` binary. Both run `svc`, `cmd connectivity` and
    // `cmd location` in the guest and read the same settings back.
    ("connectivity", Platform::Android, Support::All, Support::All),
    // `jobs` and `alarms` (#2513). Stock: `dumpsys jobscheduler`, `dumpsys alarm` and `cmd
    // jobscheduler run` over adb. Native, the app_process server's JobScheduler and AlarmManager
    // reads, is missing.
    // `media_session` (#2520): `dumpsys media_session` and `cmd media_session dispatch`, over simee's own adb client or the `adb` binary.
    ("media_session", Platform::Android, Support::All, Support::All),
    ("jobs", Platform::Android, Support::Missing, Support::All),
    ("alarms", Platform::Android, Support::Missing, Support::All),
    // `install` options (#2441). Native: the files streamed over simee's own adb client into one
    // `cmd package` install session (#4387; pushed and `pm` on Android 6 and older; simee's emu). Stock: `adb install`, `install-multiple` and
    // `pm install-existing`. iOS has one path.
    ("install", Platform::Android, Support::All, Support::All),
    // `host_app` (#4487), no device. Native: an APK's activity on host ART. Stock, the same steps on a booted device, is to come.
    ("host_app", Platform::Android, Support::All, Support::Missing),
    // iOS: the .app as one process on the iOS runtime's own libraries (experimental). Stock, the same steps on a booted simulator, is to come (#5583).
    ("host_app", Platform::Ios, Support::All, Support::Missing),
    // `host_test` (#4486), no device. Native: host ART (Android's runtime as a process on a Linux x86_64 host or an Apple silicon Mac, the pinned prebuilt
    // runtime and a JUnit runner over the dex files given). Stock: the module's `:tests` target in the project's Bazel build,
    // on a JVM with Robolectric, or the project's Gradle unit test task and its JUnit XML reports.
    ("host_test", Platform::Android, Support::All, Support::All),
    // `android_test` (#5475): the same `am instrument` lines on each device, native over simee's own adb
    // client (devices simee's emu runs), stock through the `adb` binary.
    ("android_test", Platform::Android, Support::All, Support::All),
    // `car_prepare` (#3354) installs the splits it picked through `install`'s two paths.
    ("car_prepare", Platform::Android, Support::All, Support::All),
    // `push_file` and `pull_file` (#2475). Native: simee's own adb client's sync push and pull, and
    // `pm path` through its shell (no `adb` binary or server; devices simee's emu runs). Stock: `adb
    // push`, `adb pull` and `adb shell` through the binary.
    ("push_file", Platform::Android, Support::All, Support::All),
    ("pull_file", Platform::Android, Support::All, Support::All),
    // `display_profile` (#2484). Stock: `cmd overlay`, `setprop` and `getprop` over the `adb` binary.
    // Native, the same over the guest channel, is missing.
    ("display_profile", Platform::Android, Support::Missing, Support::All),
    // `screen_lock` (#2473). `locksettings set-pin|set-password|clear`: native over simee's own adb
    // client (no `adb` binary or server), stock through the `adb` binary. The `LockSettings`
    // binder calls are not built.
    ("screen_lock", Platform::Android, Support::All, Support::All),
    // `haptics` (#2954). Both run the guest's `date` and `dumpsys vibrator_manager` (API 30:
    // `dumpsys vibrator`): native over simee's own adb client, stock over the `adb` binary.
    ("haptics", Platform::Android, Support::All, Support::All),
    // `ble_peripheral` (#2524). Native: emu's console `ble`, a peripheral on the netsimd the guest's Bluetooth joined. Stock:
    // none; neither adb nor the stock emulator's console can start one, so `backend: stock` answers `unsupported`.
    ("ble_peripheral", Platform::Android, Support::All, Support::Missing),
    // `keystore` (#2517). list and reset run the guest's `keystore_cli_v2` as the app's uid: native over
    // simee's own adb client, stock over the `adb` binary. attestation is native only (CtrlProxy's
    // WebSocket over an `adb forward`): no stock tool exports a chain, so `backend: stock` is `unsupported`.
    ("keystore", Platform::Android, Support::All, Support::All),
    // `prototype` (#3330). Native: CtrlProxy's WebSocket (`show_prototype`, `patch_prototype`,
    // `dismiss_prototype`, `inspect_prototypes`) over an `adb forward`. Stock: none; adb has no
    // command that shows or patches a prototype, so `backend: stock` answers `unsupported`.
    // `keyboard_profiles` (#2516): CtrlProxy's input method, so native only.
    ("keyboard_profiles", Platform::Android, Support::All, Support::Missing),
    ("prototype", Platform::Android, Support::All, Support::Missing),
    ("prototype", Platform::Ios, Support::All, Support::Missing),
    // `intent` and `app_links` (#2440). Native (#2617): simee's guest agent (the settings agent):
    // the intent's binder calls (`am`'s own: startActivityAsUser, broadcastIntent, startService)
    // from API 30, the agent's floor; `DomainVerificationManager` from API 31, where it starts
    // (get, and set to verified; a user selection (shell lacks its permission), verify, reset and the other states fall
    // back to stock). Stock: adb `am start|broadcast|startservice` and `pm get-app-links|
    // set-app-links|set-app-links-user-selection|verify-app-links|reset-app-links`.
    ("intent", Platform::Android, Support::Since(30), Support::All),
    // `launch` with an activity, extras, flags, a user, a wait or a `backend` (#2439): `intent`'s
    // start on the same two paths (native from API 30). A launch with none of them keeps its one
    // adb path; `malloc_stack_logging` takes none of them.
    ("launch", Platform::Android, Support::Since(30), Support::All),
    // `keyboard` and `ime_action` (#2436). Native: the observe frame's keyboard through the UI
    // reader, its global Back and `act ime_enter` (`ACTION_IME_ENTER`, API 30+); on iOS the
    // helper's frames and HID keys. Stock: Android's `dumpsys input_method` and `input keyevent`;
    // iOS has none (simctl can't read or drive the keyboard), and `keyboard.rs` refuses it as
    // unsupported.
    ("keyboard", Platform::Android, Support::All, Support::All),
    ("keyboard", Platform::Ios, Support::All, Support::Missing),
    ("ime_action", Platform::Android, Support::Since(30), Support::All),
    ("ime_action", Platform::Ios, Support::All, Support::Missing),
    // `focus_navigate` (#2522). Native: the UI reader's frames and `button`'s native presses. Stock: Android's
    // `uiautomator dump` and `input keyevent`; Apple TV has none (simctl neither reads the screen nor sends input).
    ("focus_navigate", Platform::Android, Support::All, Support::All),
    ("focus_navigate", Platform::Ios, Support::All, Support::Missing),
    // `screen_reader_nav` (#5993). Native: simee's touches and the observe reader. Stock, Android: the guest's `uinput`
    // command, with no readback of the focus; iOS: simctl has no touch input.
    ("screen_reader_nav", Platform::Android, Support::All, Support::All),
    ("screen_reader_nav", Platform::Ios, Support::All, Support::Missing),
    // `system_alert` (#3433), Android only. Native: the observe frame's alert window through the UI reader, pressed with
    // `act click`. Stock: `uiautomator dump`'s frame, pressed with `input tap` at the node's bounds.
    ("system_alert", Platform::Android, Support::All, Support::All),
    ("system_alert", Platform::Ios, Support::All, Support::Missing),
    // `record_start` and `record_stop` (#3436). Native: emu's display socket through the shared encoder (a
    // stock emulator has none, so `auto` falls back). Stock: `adb shell screenrecord` chained past its
    // 180 s limit, its files pulled and cut into the same 2 s fMP4 segments with the host's ffmpeg. A
    // recording is stopped on the path that made it.
    ("record_start", Platform::Android, Support::All, Support::All),
    ("record_stop", Platform::Android, Support::All, Support::All),
    ("app_links", Platform::Android, Support::Since(31), Support::All),
    // `app_links` on iOS (#3052). Native: swcd's database (`swc.db`) read and written in process,
    // swcd stopped around a write. Stock is missing: simctl has no associated-domains command.
    ("app_links", Platform::Ios, Support::All, Support::Missing),
    // `settle {ready: "ui"}` (#2485): how SpringBoard's screen is waited for on a booted device
    // (the quiet wait has one path). Native: reads through observe's accessibility helper until
    // SpringBoard's tree holds a labeled button. Stock: `simctl bootstatus -b`, then `simctl io
    // screenshot` until one gives a PNG. `boot {ready: "ui"}` runs the same wait
    // on the path its own `backend` picks for the boot.
    ("settle", Platform::Ios, Support::All, Support::All),
    // `wake_and_unlock` (#2450). Android: native over simee's own adb client (no `adb` binary or
    // server; devices simee's emu runs), stock through the `adb` binary; both run `input keyevent
    // KEYCODE_WAKEUP`, `wm dismiss-keyguard` and `input text`. iOS: native is the HID (Home, a
    // swipe up from the bottom edge) with SpringBoard's lock state through CoreSimulator; the stock
    // tools have no input (`simctl` sends no button or touch), so stock is missing.
    ("wake_and_unlock", Platform::Android, Support::All, Support::All),
    ("wake_and_unlock", Platform::Ios, Support::All, Support::Missing),
    // `app_ops` and `notification_policy` (#2472). Native: simee's guest agent (the settings
    // agent, an app_process server) running the appops, notification and package services' own
    // shell commands and dumps through their binders, and the settings provider's reads, as
    // shell, from API 30, the agent's floor. Stock: `appops`, `cmd notification`, `pm`, `dumpsys`
    // and `settings` over adb. Both read the same output the same way.
    ("app_ops", Platform::Android, Support::Since(30), Support::All),
    ("notification_policy", Platform::Android, Support::Since(30), Support::All),
    // `notifications` and `notification_post` (#2471) on Android: the same guest agent and `adb`
    // paths, `dumpsys notification --noredact` read the same way and `cmd notification post`.
    // iOS's `notifications` reads Notification Center by `observe`, and `notification` acts on
    // either by `observe`, `act` and simee's input. iOS's `notification_post` is a push, by `push`'s
    // two paths. On Android a channel and buttons are native only: `cmd` has no option for them.
    ("notifications", Platform::Android, Support::Since(30), Support::All),
    ("notifications", Platform::Ios, Support::All, Support::Missing),
    // What the same list gained and lost after a cursor (#5630).
    ("notifications_watch", Platform::Android, Support::Since(30), Support::All),
    ("notifications_watch", Platform::Ios, Support::All, Support::Missing),
    ("notification", Platform::Android, Support::All, Support::All),
    ("notification", Platform::Ios, Support::All, Support::Missing),
    ("notification_post", Platform::Android, Support::Since(30), Support::All),
    ("notification_post", Platform::Ios, Support::All, Support::All),
    // An app's lifecycle (#2442). Android: the same `adb shell` reads, `input keyevent 3`, `am
    // kill` and signals over simee's own adb client (native) or the `adb` binary (stock). iOS:
    // native is libproc, `foreground`'s native read, the HID's Home and kill(2); stock is `simctl
    // spawn`'s `launchctl list` and `launchctl kill`, the host's `ps -o stat=` and `foreground`'s
    // stock read. simctl has no Home, so `background_app` has no stock path on iOS.
    // `sdk_events` (#3337) reads the host's end of the SDK's own channel (`sdk_host.rs`): no stock
    // tool carries it, so `backend: stock` answers `unsupported`.
    ("sdk_events", Platform::Android, Support::All, Support::Missing),
    ("sdk_events", Platform::Ios, Support::All, Support::Missing),
    ("app_state", Platform::Android, Support::All, Support::All),
    ("app_state", Platform::Ios, Support::All, Support::All),
    ("wait_for_app_state", Platform::Android, Support::All, Support::All),
    ("wait_for_app_state", Platform::Ios, Support::All, Support::All),
    ("background_app", Platform::Android, Support::All, Support::All),
    ("background_app", Platform::Ios, Support::All, Support::Missing),
    ("crash_app", Platform::Android, Support::All, Support::All),
    ("crash_app", Platform::Ios, Support::All, Support::All),
    // `observe` (#2430, #2432). Native: the resident reader (Android's UiAutomation server, iOS's
    // in-device accessibility helper). Stock: Android's `uiautomator dump`, converted to the same
    // frame (`sim_a11y::uiautomator_wire`; docs/observe.md "The stock path" lists what a dump
    // can't give); `simctl` has no accessibility tree, so iOS's `backend: stock` answers
    // `unsupported`.
    ("observe", Platform::Android, Support::All, Support::All),
    ("observe", Platform::Ios, Support::All, Support::Missing),
    // `wait_for` (#4768) reads by `observe`.
    ("wait_for", Platform::Android, Support::All, Support::All),
    ("wait_for", Platform::Ios, Support::All, Support::Missing),
    // `share_sheet` (#4100) reads by `observe`, and works the sheet by `tap`, `swipe` and `global_action`.
    ("share_sheet", Platform::Android, Support::All, Support::All),
    ("share_sheet", Platform::Ios, Support::All, Support::Missing),
    // `set_ui_state` (#4776) reads by `observe`, and sets by `act` and `tap`.
    ("set_ui_state", Platform::Android, Support::All, Support::All),
    ("set_ui_state", Platform::Ios, Support::All, Support::Missing),
    // `act` on Android (#2432). Native: the reader's `performAction`. Stock: a stock read finds the
    // node, and `input` taps, holds, swipes or types at its bounds. `auto` acts through input only
    // when the reader couldn't start on the device (nothing was sent).
    ("act", Platform::Android, Support::All, Support::All),
    // `a11y_tree` and `a11y_element` on iOS (#2746). Native: observe's in-device accessibility
    // helper (the device's kept one, or one started for the call), the front app's windows and
    // SpringBoard's alerts over it (`sim_core::foreground::ios_front_tree`). Stock: the host's
    // accessibility translator (AccessibilityPlatformTranslation, what idb reads; about 1 to 3 s
    // the first time in a process). Measured side by side in `docs/research/a11y-tree.md`. Android's native
    // is observe's UI server, the running one or one started for the call and stopped after it;
    // stock is `uiautomator dump`, and `auto` falls back to it only when the server can't be started or read
    // (`android.rs`'s `a11y_by`). The two trees differ (#2114); native as the default is the owner's decision (#5160).
    ("a11y_tree", Platform::Android, Support::All, Support::All),
    ("a11y_tree", Platform::Ios, Support::All, Support::All),
    ("a11y_element", Platform::Android, Support::All, Support::All),
    ("a11y_element", Platform::Ios, Support::All, Support::All),
    // `a11y_audit` (#672) reads the tree as `a11y_tree` does, with the same two readers on each platform.
    ("a11y_audit", Platform::Android, Support::All, Support::All),
    ("a11y_audit", Platform::Ios, Support::All, Support::All),
    // `act` on iOS: its text edits (#2434; native: a tap, key chords and typing through simee's HID,
    // read back through observe's accessibility helper) and its node actions (#2429; native: the
    // accessibility helper's actions, a long press through HID). Stock: none; simctl has no
    // accessibility actions.
    ("act", Platform::Ios, Support::All, Support::Missing),
    // `highlight` (#2525): shapes drawn over a device's frames on the host, kept in simee's state
    // directory. Native: simee's host drawing (`sim_core::highlight`) in the desktop, screenshots,
    // recordings and streams, no device call. Stock: none; `adb` and `simctl` can't draw over a
    // device's frames, so `backend: stock` answers `unsupported`.
    ("highlight", Platform::Android, Support::All, Support::Missing),
    ("highlight", Platform::Ios, Support::All, Support::Missing),
    // `type` and `select` on iOS (#2435). Native: key reports through simee's HID (`type`'s
    // `clear` is Cmd+A and Backspace). Stock: none; simctl sends no key input. Android's have one
    // path (the console's keys and adb's paste) and refuse `backend`.
    ("type", Platform::Ios, Support::All, Support::Missing),
    ("select", Platform::Ios, Support::All, Support::Missing),
    // `logs` with `backend`, `buffer`, `since` or `clear` (#2477). Android: native is simee's
    // guest agent reading logd's `logdr` socket and clearing through `logd` (no `logcat`), from
    // API 30, the agent's floor; stock is `adb logcat -d -b ..` and `logcat -c`. iOS: native is
    // `log show` spawned through CoreSimulator; stock is `xcrun simctl spawn <udid> log show`.
    ("logs", Platform::Android, Support::Since(30), Support::All),
    ("logs", Platform::Ios, Support::All, Support::All),
    // `stand_ins` (#5473) reads the same log by the same two paths.
    ("stand_ins", Platform::Android, Support::Since(30), Support::All),
    // `signposts {action: start}` on iOS (#3305): the in-device `log stream --signpost`. Native:
    // spawned through CoreSimulator; stock: `xcrun simctl spawn <udid> log stream`. `status` and
    // `stop` act on the server's session and refuse `backend`.
    ("signposts", Platform::Ios, Support::All, Support::All),
    // On-demand traces (#668). Android: the device's `perfetto`, native over simee's adb client,
    // stock over the `adb` binary. iOS: only `xcrun xctrace` records one.
    ("trace_start", Platform::Android, Support::All, Support::All),
    ("trace_start", Platform::Ios, Support::Missing, Support::All),
    ("trace", Platform::Android, Support::All, Support::All),
    ("trace", Platform::Ios, Support::Missing, Support::All),
    // `ui_updates {source: "uikit"}` on iOS (#741): UIKit's update signposts read from one
    // `log stream --signpost` in the device. Native: `log` spawned through CoreSimulator. Stock:
    // `xcrun simctl spawn <udid> log stream`. The same `log`, arguments and lines. iOS's other
    // sources and Android's have one path each and refuse `backend`.
    ("ui_updates", Platform::Ios, Support::All, Support::All),
    // `shake` on iOS (#2486): UIKit's shake notification. Native: posted through CoreSimulator.
    // Stock: `simctl spawn <udid> notifyutil -p`. Android's has one path (the console's
    // accelerometer) and refuses `backend`.
    ("shake", Platform::Ios, Support::All, Support::All),
    // `siri` (#2486). Native: simee's in-device tool sends AssistantServices' typed request
    // (`startUIRequestWithText:`, XCUISiriService's) to assistantd. Stock: none; simctl has no Siri
    // button or assistant command, so `backend: stock` answers `unsupported`.
    ("siri", Platform::Ios, Support::All, Support::Missing),
    // `keychain_items` (#2518): simee's in-device tool, built with the app's own access groups, asks securityd. Native
    // starts it through CoreSimulator, stock with `simctl spawn`: `simctl keychain` itself only empties the whole keychain.
    ("keychain_items", Platform::Ios, Support::All, Support::All),
    // `prototype_launch` (#2528): AutoMobile's prototype agent inserted through CoreSimulator's
    // launch (`DYLD_INSERT_LIBRARIES`) and its handshake checked. Stock: none; no stock tool
    // builds, inserts or talks to the agent, so `backend: stock` answers `unsupported`.
    ("prototype_launch", Platform::Ios, Support::All, Support::Missing),
    // `ctrlproxy` (#2458): CtrlProxy's XCTest runner. Native: CoreSimulator's install, installed
    // apps and terminate. Stock: `simctl install`, `get_app_container` and `terminate`. Both start
    // it with `xcodebuild test-without-building`, the one way an XCUITest runs (simee has no
    // testmanagerd client), and read `/health` on the host's loopback.
    ("ctrlproxy", Platform::Ios, Support::All, Support::All),
    // `ctrlproxy` on Android (#3324): CtrlProxy's APK and accessibility service. Both paths are adb's
    // `install -r`, `settings` and `dumpsys`: native over simee's own adb client (a device simee's emu
    // runs), stock through the `adb` binary. The status probe's port forward is the binary's on both.
    ("ctrlproxy", Platform::Android, Support::All, Support::All),
    // `containers`, `certs` and `cert_remove` on iOS (#2743). Native: the in-process bplist reader
    // for each container's metadata and rusqlite on trustd's `TrustStore.sqlite3`, no host tool.
    // Stock: the host's `plutil` per container and the `sqlite3` CLI. Android's have one path (adb)
    // and refuse `backend`. `containers` answers a list, which the report can't stamp, so it names
    // no `backend_used`; `certs` and `cert_remove` answer objects and do.
    ("containers", Platform::Ios, Support::All, Support::All),
    ("certs", Platform::Ios, Support::All, Support::All),
    ("cert_remove", Platform::Ios, Support::All, Support::All),
    // `clipboard_get`, `clipboard_set`, `add_media` and `cert_install` on iOS (#2535). Native:
    // CoreSimulator in process (its `SimPasteboardInterface`, `addMedia:` and
    // `addCertificateAtURL:`). Stock: `simctl pbpaste`, `pbcopy`, `addmedia` and `keychain
    // add-root-cert`. Android's have one path and refuse `backend`. `clipboard_set` answers null,
    // which the report can't stamp.
    ("clipboard_get", Platform::Ios, Support::All, Support::All),
    ("clipboard_set", Platform::Ios, Support::All, Support::All),
    ("add_media", Platform::Ios, Support::All, Support::All),
    ("cert_install", Platform::Ios, Support::All, Support::All),
    // `location`, `appearance`, `content_size` and `push` on iOS (#2451). Native: CoreSimulator in
    // process. Stock: `simctl location`, `ui appearance`, `ui content_size` and `push`. Android's
    // have one path and refuse `backend`. `location`, `push` and `appearance` with a mode answer
    // null, which the report can't stamp.
    ("location", Platform::Ios, Support::All, Support::All),
    ("appearance", Platform::Ios, Support::All, Support::All),
    ("content_size", Platform::Ios, Support::All, Support::All),
    ("push", Platform::Ios, Support::All, Support::All),
    // The rest of the one-shot device calls: `simctl openurl` and `status_bar override|list|clear`.
    // `clear_status_bar` answers null.
    ("open_url", Platform::Ios, Support::All, Support::All),
    ("status_bar", Platform::Ios, Support::All, Support::All),
    ("clear_status_bar", Platform::Ios, Support::All, Support::All),
    // An app's install, uninstall, launch and terminate on iOS (#2451): `simctl`'s of the same names.
    ("install", Platform::Ios, Support::All, Support::All),
    ("uninstall", Platform::Ios, Support::All, Support::All),
    ("terminate", Platform::Ios, Support::All, Support::All),
    ("launch", Platform::Ios, Support::All, Support::All),
    // A simulator made, copied, booted, shut down, erased and deleted (#2451): `simctl`'s of the same names.
    // Both paths pick the type and runtime, and relocate a copy, the same way. `erase` and
    // `delete` answer null, as a plain `shutdown` does; `shutdown {force}` is native only.
    ("create", Platform::Ios, Support::All, Support::All),
    ("clone", Platform::Ios, Support::All, Support::All),
    ("boot", Platform::Ios, Support::All, Support::All),
    ("shutdown", Platform::Ios, Support::All, Support::All),
    ("erase", Platform::Ios, Support::All, Support::All),
    ("delete", Platform::Ios, Support::All, Support::All),
    // A simulator moved to another device set (#5613): CoreSimulator's clone into it, or `simctl clone`'s.
    // Android's moves files itself and refuses `backend`.
    ("relocate", Platform::Ios, Support::All, Support::All),
    // `add_files` (#3047). Android: both push over adb and run `add_media`'s scan and media store
    // read; native asks simee's guest agent (the provider's `scan_file` call and a query as shell,
    // from API 30, the agent's floor), stock runs the guest's `content` command. iOS: native copies
    // into the local File Provider's storage; simctl has no command for the Files app, so stock
    // is missing.
    ("add_files", Platform::Android, Support::Since(30), Support::All),
    ("add_files", Platform::Ios, Support::All, Support::Missing),
    // `widgets` (#3050). Native: simee's guest agent from API 30 (the appwidget service's dump,
    // and bind and delete as its own host) and observe's frame for `read`. Stock: `dumpsys
    // appwidget` and `uiautomator dump` for `list` and `read`; no shell command binds, places or
    // deletes a widget, so stock refuses `bind`, `place` and `remove` in its check. `list` and `read` never fall back
    // after a native failure (`widgets` is classed as acting): only a failed native check, such as
    // no agent on this host, runs stock; a failed dump or observe frame is the error.
    ("widgets", Platform::Android, Support::Since(30), Support::All),
    // `sdk_request` and `sdk_capabilities` (#3338). Native: simee's SDK channel (emu's NAT redirect, a
    // simulator's loopback port, or an `adb reverse` port the SDK dials). Stock: none; adb and simctl
    // have no way to ask an app's SDK, so `backend: stock` answers `unsupported`.
    ("sdk_request", Platform::Android, Support::All, Support::Missing),
    ("sdk_request", Platform::Ios, Support::All, Support::Missing),
    ("sdk_capabilities", Platform::Android, Support::All, Support::Missing),
    ("sdk_capabilities", Platform::Ios, Support::All, Support::Missing),
    // `tooling_xcode {action: install}` (#3662), its other calls have one path and refuse `backend`. Native: simee's
    // `.xip` reader. Stock: `xip --expand`. It picks for itself: only a format native doesn't read goes on to stock.
    // `from` downloads the `.xip` the same way for both readers. With neither it nor `xip`, native waits for the browser's download; stock is an installed `xcodes` or `mas`, only when asked for.
    ("tooling_xcode", Platform::Ios, Support::All, Support::All),
    // How a missing Xcode gets here: that browser step, or an installed `xcodes`.
    ("tooling_setup_plan", Platform::Ios, Support::All, Support::All),
    ("tooling_setup", Platform::Ios, Support::All, Support::All),
];

/// Whether `method` may change the device: anything the catalog doesn't call read-only (an
/// unclassified method counts as mutating), so a failed call that may have run never falls back.
pub fn mutating(method: &str) -> bool {
    !crate::catalog::effect(method).is_some_and(crate::catalog::Effect::read_only)
}

/// What `method` declares on `platform`, if it has two backends at all.
pub fn declared(method: &str, platform: Platform) -> Option<Declared> {
    DECLARED.iter().find(|(m, pl, _, _)| *m == method && *pl == platform).map(|(_, _, native, stock)| Declared {
        native: *native,
        stock: *stock,
        mutating: mutating(method),
    })
}

/// The paths `method` runs by on `platform`: the declared ones, else native only.
pub(crate) fn paths(method: &str, platform: Platform) -> Declared {
    declared(method, platform).unwrap_or(Declared { native: Support::All, stock: Support::Missing, mutating: mutating(method) })
}

/// Whether `method` takes `backend` on any platform.
pub fn is_declared(method: &str) -> bool {
    DECLARED.iter().any(|(m, _, _, _)| *m == method)
}

/// `help`'s `backends` for `method`: per platform, each path as `"all"`, `"missing"` or
/// `{"since": <OS major>}`. `None` for a method with one path.
pub fn help(method: &str) -> Option<Value> {
    let shown = |s: Support| match s {
        Support::Missing => json!("missing"),
        Support::All => json!("all"),
        Support::Since(v) => json!({"since": v}),
    };
    let mut out = serde_json::Map::new();
    for (_, platform, native, stock) in DECLARED.iter().filter(|(m, _, _, _)| *m == method) {
        out.insert(platform.as_str().to_owned(), json!({"native": shown(*native), "stock": shown(*stock)}));
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// The `backend` parameter, checked before anything runs: a value that isn't a backend, or a
/// backend given to a method with one path, is refused rather than ignored.
pub fn check_param(method: &str, p: &Value) -> Result<(), String> {
    let Some(v) = p.get("backend").filter(|v| !v.is_null()) else { return Ok(()) };
    let Some(text) = v.as_str() else { return Err(format!("backend must be a string ({})", Requested::CHOICES)) };
    Requested::parse(Some(text))?;
    if is_declared(method) { Ok(()) } else { Err(format!("`{method}` has one path (simee's own) and takes no `backend`")) }
}

/// Refuses `backend` on a route of `method` that doesn't go through [`run`] (`why` names it:
/// Android's `display: car` is the head unit's one path), so a caller who asked for a path is
/// never answered by another one silently.
pub fn refuse_on_bypass(method: &str, p: &Value, why: &str) -> Result<(), String> {
    match p.get("backend").filter(|v| !v.is_null()) {
        Some(_) if is_declared(method) => Err(format!("`{method}` {why} has one path and takes no `backend`")),
        _ => Ok(()),
    }
}

/// Runs `method` on a `platform` device by the `backend` its parameters ask for. `native` and
/// `stock` are its two paths, each a `(check, act)` pair given `ctx` (`sim_core::backend::run`):
/// the check looks before anything reaches the device, and only its error lets a mutating method
/// fall back. A `check` must therefore do no device work: only that convention keeps the fallback
/// of a mutating method safe, since a check that touched the device could act and then fail. `os` gives the device's OS major version, read only when a declared path has a
/// minimum. An object result carries `backend_used` and, after a fallback, `fallback_reason`. A
/// method not declared on `platform` runs native only.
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
    sim_api_core::backend::run(method, platform, &paths(method, platform), p, ctx, os, native, stock)
}

/// The fields of `method`'s result that legitimately differ between its two paths, which the
/// parity harness leaves out of its comparison (`sim_core::backend::parity_diff`): the image
/// bytes of a screenshot (compared by pixels instead), and where they went; what only one path
/// of `foreground` reads.
pub fn parity_ignored(method: &str) -> &'static [&'static str] {
    match method {
        "screenshot" => &["png", "jpeg", "raw", "hash", "path", "captured_ns"],
        // How long each waited and how many changes it saw: the paths poll at different rates and
        // count different frames (every window vs the app's). Which app stock counted is its own.
        "wait_idle" => &["waited_ms", "frames", "polls", "bundle_id", "first_frame_ms", "ignored"],
        // What each path ran: `am`'s or `pm`'s command lines, or the agent's binder calls.
        "intent" => &["command"],
        // Which process the app got: each path starts it anew.
        "launch" => &["pid"],
        "app_links" => &["commands"],
        // How long each took and each one's own bookkeeping: its processes and runtime, Gradle's command line and
        // reports, what it printed, notes (stock's says an assumption failure reads as ignored), and a failure's stack frames
        // (each runtime's own: the e2e test compares their first lines, the throwable and its message).
        // How long each took, which device had which class, and a stack's own times.
        "android_test" => &["duration_ms", "list_ms", "install_ms", "devices", "stack"],
        "host_test" => &[
            "duration_ms",
            "prepare_ms",
            "prepared_with",
            "output",
            "output_truncated",
            "runtime",
            "pids",
            "shards",
            "jobs",
            "bazel",
            "gradle",
            "notes",
            "timeout_s",
            "current",
            "stack",
        ],
        // The `content` command line, or the provider call the agent made.
        "content" => &["command"],
        // What each path ran, and the media store's row ids (each run adds new rows).
        "add_files" => &["commands", "scan", "uri", "name", "device_path"],
        // The `ime` command lines, or the input_method shell commands the agent ran.
        "ime" => &["commands"],
        // The guest's and the host's clocks, read a moment apart by each path.
        "clock" => &["epoch_s", "host_epoch_s", "skew_s"],
        // iOS's stock tools have no source for the interface orientation or the App Switcher.
        "foreground" => &["orientation", "app_switcher"],
        // Timings and how many reads each took (#2485).
        "settle" => {
            &["settle_s", "ui_s", "cpu_pct", "foreground_cpu_pct", "background_cpu_pct", "cpu_s", "background_cpu_s", "procs", "trace"]
        }
        // dumpsys names no keyboard window and no key label; each path says what it sent.
        "keyboard" => &["window", "return_label"],
        "ime_action" => &["via"],
        // A dump names windows and nodes its own way, and its text fields carry no description of their own.
        "focus_navigate" => &["path", "focused_element"],
        // No stock command says where TalkBack's focus is.
        "screen_reader_nav" => &["moves", "moved", "changed", "focused", "visited", "note", "focus_error"],
        // Each path's window is timed on the host around its own stream, and kept as its own
        // performance record (#741).
        "ui_updates" => &["duration_ms", "record"],
        // Two recordings are never the same: each its own record, times, size and measurements.
        "trace_start" => &["trace_id", "started_ms"],
        "trace" => &["id", "t0", "t1", "bytes", "dir", "artifact", "summary"],
        // Each path presses its own way, and names windows and nodes its own way: the reader's window ids and
        // source node keys, or a dump's hashed window ids and path keys (#2431).
        "system_alert" => &["via", "window", "key"],
        // Frame times are each encoder's own: the bytes, segments and the span differ between the paths, and so do the
        // ids, the directory and what only the native path has (a lease and a shared encoder).
        "record_start" => &[
            "id",
            "dir",
            "lease_token",
            "lease_s",
            "shared_encoder",
            "fps",
            "max_size",
            "bitrate",
            "size",
            "segment_s",
            "screen_note",
            "reason",
        ],
        "record_stop" => {
            &["id", "dir", "bytes", "span", "video", "clock", "tracks", "warnings", "origin", "created", "updated", "keep", "markers"]
        }
        // How long each path took, and which report it found (the same one, read the same way).
        // A dump names windows and nodes its own way, and takes longer.
        "wait_for" => &["waited_ms", "polls", "target"],
        "set_ui_state" | "notification" => &["waited_ms"],
        "wait_for_app_state" | "background_app" => &["waited_ms"],
        // A crash is of a new process each run: its pid and report differ.
        "crash_app" => &["waited_ms", "pid", "report"],
        // Each start is a new xcodebuild with its own pid, wait and log file (#2458); a status
        // probe forwards a free host port of its own (#3324).
        "ctrlproxy" => &["pid", "waited_ms", "log", "probe_port"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The method table's parameters of `method`.
    fn params_of(method: &str) -> &'static str {
        crate::METHODS.iter().find(|(m, _, _)| *m == method).map(|(_, p, _)| *p).unwrap_or_else(|| panic!("{method} isn't in METHODS"))
    }

    #[test]
    fn every_declared_method_takes_backend_and_every_method_that_takes_it_is_declared() {
        let param = format!("backend?({})", Requested::CHOICES);
        for (m, platform, native, stock) in DECLARED {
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
        for (m, platform, _, _) in DECLARED {
            let source = match platform {
                Platform::Ios => {
                    concat!(
                        include_str!("ios.rs"),
                        include_str!("ios/text.rs"),
                        include_str!("ios/ready.rs"),
                        include_str!("ios/relocate.rs"),
                        include_str!("ios/shake.rs"),
                        include_str!("ios/siri.rs"),
                        include_str!("ios/ctrlproxy.rs"),
                        include_str!("ios/keychain.rs"),
                        include_str!("ios/stock_apps.rs"),
                        include_str!("ios/stock_lifecycle.rs"),
                        include_str!("ios/stock_settings.rs"),
                        include_str!("ios/stock_tools.rs"),
                        include_str!("observe.rs"),
                        include_str!("focus_navigate.rs"),
                        include_str!("screen_reader_nav.rs"),
                        include_str!("sdk_events.rs"),
                        include_str!("system_alert_ios.rs"),
                        include_str!("ios/resources.rs"),
                        include_str!("ios/push_readiness.rs"),
                        include_str!("host_app_ios.rs"),
                        include_str!("prototype.rs")
                    )
                }
                Platform::Android => {
                    concat!(
                        include_str!("observe.rs"),
                        include_str!("focus_navigate.rs"),
                        include_str!("screen_reader_nav.rs"),
                        include_str!("sdk_events.rs"),
                        include_str!("android.rs"),
                        include_str!("android_connectivity.rs"),
                        include_str!("android_display_profile.rs"),
                        include_str!("android_locale.rs"),
                        include_str!("android_app_ops.rs"),
                        include_str!("android_background.rs"),
                        include_str!("android_media_session.rs"),
                        include_str!("android_push_readiness.rs"),
                        include_str!("android_screen_lock.rs"),
                        include_str!("android_ctrlproxy.rs"),
                        include_str!("android_haptics.rs"),
                        include_str!("android_keystore.rs"),
                        include_str!("prototype.rs"),
                        include_str!("ble_peripheral.rs"),
                        include_str!("android_transfer.rs"),
                        include_str!("android_wake_unlock.rs"),
                        include_str!("android_logs.rs"),
                        include_str!("android_stand_ins.rs"),
                        include_str!("add_files.rs"),
                        include_str!("content_seed.rs"),
                        include_str!("android_resources.rs"),
                        include_str!("android_widgets.rs"),
                        include_str!("host_app.rs"),
                        include_str!("host_test.rs"),
                        include_str!("android_test.rs"),
                        include_str!("android_car_prepare.rs"),
                        include_str!("system_alert.rs")
                    )
                }
            };
            // An app's lifecycle (#2442): one module per platform runs each of its methods by name.
            if crate::app_state::METHODS.contains(m) {
                let module = match platform {
                    Platform::Ios => include_str!("ios/app_state.rs"),
                    Platform::Android => include_str!("android_app_state.rs"),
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
                crate::keyboard::is_method(m) && include_str!("keyboard.rs").contains("crate::backend::run(\n                method,");
            // `a11y_tree` and `a11y_element` run through one call per platform, given the method's name.
            let a11y = matches!(*m, "a11y_tree" | "a11y_element" | "a11y_audit")
                && match platform {
                    Platform::Ios => include_str!("ios.rs")
                        .contains("crate::backend::run(\n            method,\n            sim_core::platform::Platform::Ios,"),
                    Platform::Android => include_str!("android.rs")
                        .contains("crate::backend::run(\n        method,\n        sim_core::platform::Platform::Android,"),
                };
            // `highlight` is host drawing, the same on both platforms: one call in its own module.
            let highlight =
                crate::highlight::is_method(m) && include_str!("highlight.rs").contains("crate::backend::run(\n        \"highlight\",");
            // `sdk_request` and `sdk_capabilities` run through one call, given the method's name.
            let sdk = crate::sdk_request::is_method(m) && include_str!("sdk_request.rs").contains("crate::backend::run(\n        method,");
            // `trace` and `trace_start` run through one call per platform, given the method's name.
            let trace = crate::trace::is_method(m) && include_str!("trace.rs").contains("crate::backend::run(\n        method,");
            // iOS's clipboard methods run through one call (`ios.rs`'s `clipboard`), given the method's name.
            let clipboard = matches!(*m, "clipboard_get" | "clipboard_set")
                && include_str!("ios.rs").contains("crate::backend::run(\n        method,\n        sim_core::platform::Platform::Ios,");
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
        for (m, platform, _, _) in DECLARED {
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
}
