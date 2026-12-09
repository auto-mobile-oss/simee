# crates/sim-api: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

the JSON-lines unix socket API:

- `android_content.rs` (`content` on Android, #2476: a content provider's query, insert, update, delete and call over adb's `content` command, output read for the failures it exits 0 on; native declared missing; parsing in `sim_core::content_provider`)
- `android_ime.rs` (`ime` on Android, #2438: list, enable, disable, set, current and reset over adb's `ime` and `settings`, each change read back; `set` reports the previous method; native declared missing)
- `android_system.rs` (`system` and `clock` on Android, #2446: do not disturb, animation scales, brightness, screen timeout and the guest wall clock set over adb and read back, on `android_settings_provider`; native declared missing)
- `android_settings_provider.rs` (`settings` on Android, #2444: get, put, delete and list in the system, secure and global tables, per user; native through simee's settings agent (`sim_android::settings_agent`, #2603, API 30+), stock `adb shell settings`, both a `Provider`; put and delete read the key back)
- `android_intent.rs` (`intent` and `app_links` on Android, #2440: stock over adb's `am` and `pm`; native, #2617, through simee's guest agent (`sim_android::settings_agent`): the intent's binder calls from API 30, `DomainVerificationManager` from API 31; reading `sim_core::intent` and `sim_core::app_links`)
- `android_users.rs` (`users` and `getprop` on Android, #2474: stock over adb's `pm list users`, `am get-current-user` and `getprop`, the keys picked here so no caller text reaches the guest's shell; native declared missing; `exec {root: true}`'s probe is `sim_android::users`)
- `android_wake_unlock.rs` (`wake_and_unlock` on Android, #2450: `sim_core::wake_unlock`'s plan over `adb shell` (the wake key, `wm dismiss-keyguard`, `input text` for the PIN on no host command line (`Adb::shell_unlisted`), the lock read as `foreground` reads it and the PIN bouncer from SystemUI's dump), native over simee's adb client or stock through the `adb` binary; the call's parameters, shared with iOS, whose path is in `ios.rs`)
- `app_export` and `app_import` (`app_bundle.rs`: both platforms' API halves; iOS's host side in `ios.rs`)
- `android_app_state.rs` (an app's lifecycle on Android, #2442: `app_state.rs`'s `Lifecycle` over adb: one `adb shell` read of `pidof`, the process's `cgroup.freeze` and the resumed activity, `input keyevent 3`, `am kill`, a signal to the app's process and its DropBox report by pid; native over simee's own adb client, stock the `adb` binary)
- `app_state.rs` (an app's lifecycle on both platforms, #2442: `app_state`, `wait_for_app_state`, `background_app` and `crash_app` as one `Request` run over a platform's `Lifecycle`: the order of reads, Home, kills and the crash's report wait, and the answers)
- `app_info.rs` (`app_info`, #2443: Android's stock path over adb (`dumpsys package` and the base APK's signing block), the iOS bundle reader both iOS paths share (Info.plist binary or XML, the executable's signature and entitlements), and iOS native's bundle-container lookup; the arms and iOS stock's `simctl get_app_container` are in `android.rs` and `ios.rs`)
- `backend.rs` (two backends per capability, #2428: `DECLARED`, each method's native and stock paths per platform; `check_param` for `backend`; `run`, which a method calls with its two closures and which stamps `backend_used` and `fallback_reason`; `help`'s `backends`; the parity harness's per-method ignored fields)
- `android_app_ops.rs` (`app_ops` and `notification_policy` on Android, #2472: stock only; `appops`, `cmd notification` and `settings` over the `adb` binary, each result read back and each zero-exit failure read from the output)
- `device_queue.rs` (mutating calls on one device run one at a time in arrival order, #2461: keyed tickets, a re-entrant call on the same thread passes through, a bounded wait)
- `icon_drag_shim.rs` (`drag_and_drop`'s `icon_drags` on iOS, #1841: stages `native/icon_drag_shim.c`, which keeps iOS 27.2's SpringBoard from pausing home-screen icon views for reason 0x20 so a touch drag can lift them, and puts it in or takes it out of the device launchd's `DYLD_INSERT_LIBRARIES`; `ios.rs` restarts SpringBoard when that changed)
- `idle.rs` (`wait_idle`'s options for both platforms, and Android's two paths, #2448: emu's frame count over its console or the app's `dumpsys gfxinfo` count, polled through `sim_core::idle::Counted`; the pick runs through `backend::run`, the wait after it)
- `keyboard.rs` (`keyboard` and `ime_action` on both platforms, #2436: native reads the observe frame through the UI reader, hides with its global Back (Android) or F13 (iOS) and acts with `act ime_enter` or a tap on iOS's return key; stock is Android's `dumpsys input_method` and `input keyevent`; each path looks and refuses before it sends)
- `keyboard_tests.rs` (`keyboard.rs`' tests: both paths on a fake reader, fake iOS keys and a fake guest, and their parity on one screen)
- `lease.rs` (`device_lease`, #2461: the process's lease table over `sim_core::device_lease`, and the gate `methods::call` runs before a mutating call on a device: refuse another owner's, then take a turn in `device_queue.rs`)
- `tasks.rs` (`tasks` and `window_mode` on Android, #2483: stock only; the dump read, the plan run candidate by candidate with the dump read back after each, and the freeform settings turned on and reported)
- `METHODS` table and dispatcher (`methods.rs`)
- parameter parsing (`params.rs`)
- `observe.rs` (`observe` and `watch`, #2121, and `act`, `global_action` and `hit_test`, #2115 (Android's UiAutomation server only; `hit_test` reads one observe frame, so it works on iOS too): the device's UI reader, Android's UiAutomation server through `sim_android::ui`, iOS's in `observe_ios.rs` (`unsupported` off macOS); `automation: "assert"`; `observe_stop`; one cursor feed per device in the serving process, as `prefs_watch` keeps one; the wire format's error codes; `observe/tests.rs` drives it with a fake reader)
- `node_text.rs` (`act`'s `set_text`, `append_text` and `clear_text` on iOS, #2434: the parameters checked, the steps of `sim_core::node_text` run against an `Editor` (observe reads, a tap, key chords, typing) with the focus and read-back waits, and the answer's `value`, `secure` and `verified`; tested with a fake field in `node_text_tests.rs`; the macOS `Editor` over the observe reader and HID input is `ios/text.rs`)
- `observe_ios.rs` (macOS: iOS's `observe` and `watch` reader, #2180: one accessibility helper per device kept by a long-lived process and shared by `observe` and the watch feed, v1 frames through `sim_core::a11y::ios_wire`, diffs from `sim_coresim::Watch`'s changes, the opt-in automation assert, `observe_stop` stopping the helper)
- `record/` (`record_*`, `recordings`, `recording`, `recording_events`, `recording_frame` and `recording_delete`, #1040, #1050: `mod.rs` the process's take registry, leases and the methods, and the routing of the owner's methods
  - `owner.rs` the device's recorder owner, #1064 (`owner.lock`, `owner.json`, `owner.sock`, who owns a device, the owner cache);
  - `feed.rs` `record_feed`'s sending queue;
  - `events.rs` the events track's source (the dispatcher hook: input, device and app calls on a recorded device become `events.jsonl` rows, `note_input` for direct input, #1041);
  - `worker.rs` who starts the transcode worker (startup scan, the detached child);
  - `read.rs` `recording_events` (pages of a track, `q`, redaction, `reveal`);
  - `export.rs` `recording_export` (a registry of formats; `har` first, #1069);
  - `attach.rs` `recording_attach` and the automatic attach of a perf record committed during a recording (#1045);
  - `perf_window.rs` `perf/samples.jsonl`: the 1 Hz frame samples of a take, and the perf store's gaps filled at stop;
  - `frame.rs` `recording_frame` (the segments' GOP decode or the WebM through ffmpeg, the 8-frame cache);
  - `decoder.rs` `RecordingDecoder`, the desktop player's persistent decoder (#1054: one frame at a time into a `Codec` kept open, the host's ffmpeg reading IVF or OpenH264; tests in `decoder_tests.rs`, ffmpeg's SKIP unless `SIMEE_REQUIRE_FFMPEG`);
  - `take.rs` one take's worker on a subscription to the device's shared encoder (`sim_encode::hub`);
  - `segments.rs` the 2 s fMP4 segments (`Cutter` in memory, shared with the ring), `init.mp4` and `index.jsonl`;
  - `ring.rs` `record_ring` and `record_save` (#1049: the ring's worker in the owner, saves rebased through `tfdt_base_ns`, admission's reservation);
  - `status.rs`;
  - tests on fake media everywhere unix and, with `--features openh264`, on the real encoder and `simee-whep-tests`' synthetic display),
- server and client (`lib.rs`)
- the performance store's `perf_*` (`perf.rs`)
- the device's shared pointer mark (`pointer-mark`) and its lock (`pointer-mark.lock`) (`pointer_mark.rs`, #2192): the iOS `pointer` and `scroll` calls wait for, refuse, keep and let go of it there, tested on any host
- the iOS backend's methods (`ios.rs`; `ios/app_state.rs`: an app's lifecycle, #2442, natively through libproc, `foreground`, the HID and kill(2), stock through `simctl spawn launchctl` and the host's `ps`; `ios/golden.rs`: `golden_ensure`, `golden_list` and `boot_many {clone_from}`'s clones, #1100; `ios/text.rs`: `act`'s text edits, #2434, the only `act` iOS runs; on non-macOS hosts `ios_unavailable.rs`; `ios_logs.rs`: `logs {stream: true}`'s kept streams, a lock per device, stopped by a signal outside every lock and at shutdown, #139)
- the Android backend's methods (`android.rs`; `app_compat`, Android's compat changes per app, in `android_compat.rs`; `push_file` and `pull_file` in `android_transfer.rs`: a file to or from the device, or an app's APKs, over the `adb` binary with `pm path` quoted, #2475; `display_profile` in `android_display_profile.rs`: the cutout and navigation overlays, an OEM persona's display facets and force dark over `adb shell`, plus `rotate`'s lock, #2484; `screen_lock` in `android_screen_lock.rs`: the screen lock credential over `locksettings`, never logged, #2473; `connectivity` in `android_connectivity.rs`: Wi-Fi, mobile data, Bluetooth, NFC, airplane mode and location, set and read back over simee's adb client or the `adb` binary, #2445; the memory tools and their perf-store records in `android_mem.rs`; `android_ui_updates.rs`: `ui_updates` from the Compose inspector, or with `source: "trace"` from a Compose app's own trace sections; `android_vm_profile.rs`: `profile_vm`, emu's hypervisor samples symbolized with the guest's kallsyms into folded stacks and a Perfetto trace, #186)
- the `tooling_*` methods (`tooling.rs`, `tooling/`; Apple's half in `apple.rs`)
- `scene_record/` (`scene_record`, #2155: a scene timeline rendered to an MP4 and/or PNG sequence in software on the take's own clock, `scene_record/tests.rs`; `scene_record.rs` is the method)
- `storage_leftovers.rs` (`storage`'s CoreSimulator per-device temp and log directories of devices that are gone, #2748: the macOS reads behind `sim_core::coresim_leftovers`, and their removal by `reclaim`; fake roots and sets in `storage_leftovers_tests.rs`)
- `storage_runtimes.rs` (`storage`'s `runtime_advice`, #2752: the macOS reads behind `sim_core::runtime_advice`; read-only)
- `tooling_install` (`tooling/install.rs`: the first install of a system image, platform-tools or the renderer through the download policy and the space check, with fake lookups in `install_tests.rs`)
- `tooling_apply` and `tooling_rollback` (`tooling/change.rs`: stage and switch packages through the policy and the in-use check, `when: idle` waiting inside the call; the files are `emu-sdk`'s `stage.rs`)
- `tooling_check` (`tooling/check.rs`: installed against the SDK manifests per install channel, `last-check.json` and the daily background check; the comparison is `emu-sdk`'s `update.rs`, and its install marker `local.rs`' `.simee-install.json`)
- `tooling_cleanup` (`tooling/cleanup.rs`: the dry-run plan and its `plan_token`, then only that plan's candidates, each re-checked before it goes; compaction punches holes through `emu-sparse`; the plan's data and token are `sim_core::tooling_cleanup`; iOS is #864's follow-up)
- `tooling_inventory` (`tooling.rs`: the SDK's packages, simee's renderer, every known AVD home's AVDs, orphans and goldens; `tooling/registry.rs`: the AVD homes and device sets simee has used, #834)
- `tooling_policy` and `tooling_pin` (`tooling/policy.rs`: `<state dir>/tooling.json`, the lock file)
- `tooling_stage`
- `transport.rs` (the `Stream` and `Listener` the server and client use: a Unix socket, or a named pipe only its owner can open on Windows, whose server a client checks; docs/api.md "Transport").
  The CLI, the socket and the desktop panel all go through it; add a capability here once and every surface gets it.
- `ui_symbols.rs` (`ui_updates` on iOS, #734: each view's body file and line from the build's dSYM, found by parameter, beside the bundle or by Spotlight; `nm`, `swift-demangle` and `atos` with a timeout, cached by UUID)
- `ui_trace.rs` (`ui_updates` on iOS: the files it shares with `native/uitrace.c`, the library `launch {ui_trace}` inserts so SwiftUI traces its own updates)
- `video.rs` (a device's live H.264 for a viewer in this process, #1175: a short-queued subscription to the device's shared encoder, an IDR first)
- `xctrace.rs` (running xctrace with a deadline)
