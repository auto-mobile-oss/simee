# Changelog

Notable changes to simee. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and versions follow [Semantic Versioning](https://semver.org/). Don't edit this file in a
change: add a fragment under [changelog.d/](changelog.d/README.md), and `scripts/release.sh`
moves the fragments, and any entries already under `## [Unreleased]`, under the new version.

## [Unreleased]

## [0.5.1] - 2026-12-11

### Fixed

- simee builds and runs on macOS 15 and earlier again (#3105). 0.5.0 linked the system SQLite, but rusqlite needs SQLite 3.44, which macOS ships only from macOS 26. So `cargo install simee` 0.5.0 fails to link on older macOS, and its binary wouldn't launch there; 0.5.0 never got binary releases for that reason. SQLite is now compiled into simee.

## [0.5.0] - 2026-12-11

### Added

- iOS goldens (#1100): `golden_ensure`, `golden_list` and `boot_many {clone_from}`; each boot slot clones its own device just before booting it, and a golden can take a launchd profile for its one boot so its clones inherit a cheaper device.
- Desktop, Windows look (#2020): the Fluent UI System Icons (MIT) draw in place of the SF-style set, and the type is Segoe UI Variable with Cascadia Mono and the Fluent ramp (14-pt body, 12-pt caption). Set `SIMEE_LOOK=windows` to see it on macOS or Linux, where scenes use Selawik for Segoe UI's widths. The macOS look is unchanged.
- `observe`, `watch`, `observe_stop` and `act` (#2121, #2118, #2429): every window on every display with its accessibility tree in one read by a resident reader on the device (Android: a UiAutomation server started with `app_process`, no APK; iOS: an in-device accessibility helper), diffs as the screen changes, and accessibility actions on a node, in wire format v1 (docs/observe.md).
- Desktop headless video without ffmpeg (#2164): `--video out.mp4` encodes in process with simee's own H.264 encoder when ffmpeg isn't on the PATH (or with `--video-encoder simee`), each frame stamped with its virtual time; with ffmpeg present, runs behave as before.
- Android devices that simee's emulator runs no longer need the `adb` binary for shell commands, push, pull and APK installs: simee speaks the adb protocol to the device itself, with the user's `~/.android/adbkey` (created if missing). `SIMEE_ADB=native|binary|auto` picks the transport; `auto`, the default, falls back to the binary for other emulators.
- `simee devices` works as an alias of `simee list`, the name the API method and the MCP tool use; `simee --help` shows it.
- `create {install, boot}` (#2374) installs a missing system image or runtime, creates and boots in one step, and `tooling_install` installs system images, platform-tools and the renderer.
- `simee doctor --fix` runs the fixes that need no sudo or Apple ID after one confirmation, and `doctor` compares CoreSimulator's version with the selected Xcode's (#2382).
- `doctor` is an API method and MCP tool on both platforms (#2382), with KVM and WHPX floors and a fix per finding; the desktop has a Health page built on it.
- Two backends per device capability (#2428): the methods that have both a stock-tool path (`adb`, `xcrun simctl`) and simee's native path take `backend: auto|native|stock`, the result says which ran (`backend_used`, and `fallback_reason` after a fallback), and `help` lists each method's paths per platform, with `missing` where one isn't built yet.
- `app_state`, `wait_for_app_state`, `background_app`, `crash_app`, `foreground`, `app_info`, `keyboard`, `ime_action` and `wake_and_unlock` on Android and iOS (#2442, #2443, #2436, #2447, #2450).
- Android device methods (#2437-#2447, #2472-#2476, #2484, #2513, #2514, #2589): `settings`, `content`, `ime`, `intent`, `app_links`, `system`, `clock`, `connectivity`, `display_profile`, `screen_lock`, `users`, `getprop`, `jobs`, `alarms`, `app_ops`, `notification_policy`, `app_compat`, `push_file`, `pull_file` and more `fault` kinds, with raw keycodes, key combinations and long presses on `key`, and install options (`downgrade`, `grant_all`, `test`, `user`, splits, `existing`).
- CtrlProxy, the Android accessibility service, IME and device admin app, and its protocol are imported from AutoMobile into `ondevice/android` (#2454): same package name and protocol, built by simee. CI builds its debug APK and runs the modules' unit tests. The Koog AI recovery agent in the JUnit runner is not imported (#2490).
- `device_lease` (#2461): an owner leases a device for a time, and other owners' mutating calls on it are refused with `device_owned_by_other` while reads still work; requests to one device are serialized.
- `screen_awake` and `appearance {follow_host}` (#2463), restored when a device lease ends.
- `reset` (#2464) returns a booted device to a recorded baseline on Android and iOS, keeping AutoMobile's driver by default.
- `shake` on iOS (#2486): the SimulatorShake notification through CoreSimulator, or simctl.
- `highlight` (#2525): rectangles, circles, hand-drawn circles and labels kept per device and drawn over screenshots (`highlights: true`) and Linux streams; the device itself is untouched.
- Prototype specs (#2526, #2781): `sim-prototype` validates a prototype contract (limits, capability gates, JSON-path errors), keeps revisions and applies patches, a Rust port of AutoMobile's validator with its corpus.
- The prototype template app (`prototype-app-shell`) and ProtoViewer, the standalone app that opens saved prototypes, are imported from AutoMobile into `ondevice/android` (#2527), without ProtoViewer's agent. `scripts/ondevice-build.sh` builds their debug APKs and runs their unit tests. Opening a saved prototype on an AVD is not yet verified.
- `park` and `unpark` on Android under emu (#2717): the guest clock freezes and steps forward on unpark; `boot_many {park_spare}` parks spares; a `virtio_balloon` gives memory back without root (`balloon`, `balloon_mib`).
- `audio_transcribe` (#3012): Whisper speech to text of a captured WAV, behind a feature.
- `watch` (#3048) carries transient Android UI as it shows: toasts, accessibility announcements and snackbars.
- `install {if_changed}` skips an identical build (iOS 445 to 117 ms, Android 66 to 20 ms), and `reset_data` clears its data (#3051).
- `memory_sample` and `simee memory-watch` on iOS (#3085): a device's phys_footprint peak, sampled.
- `privacy` (#3090) denies, resets and reads a permission as well as granting and revoking, on Android and iOS.
- `touch_latency` (#3091): touch-to-frame latency on Android, taps and swipes, measured from simee's input to the first frame that changed.
- `screenshot_compare` and `screen_compare` (#3113): a perceptual diff of two screens (CIEDE2000 delta-E per pixel, regions mapped to tree nodes) and a same-screen score.
- `haptics` on Android (#3131): record the vibration and haptic events apps ask for and read them back.
- `add_files` (#3132) puts documents where the system file picker and the Files app find them, on Android and iOS.
- iOS universal links on the simulator (#3133): `app_links` reads and overrides the associations, and `open_url {route: "app"}` opens an https link in its app without the domain's server.

### Changed

- Android `clipboard_set` (#1420): over 1,000,000 bytes it still sets the text and answers a `warning`. An app reads the clip in one binder transaction, and pasting 1 MiB killed the app on API 30, 35 and 36.
- New library crates split out of `simee-core` (#2633, #2636, #2638): `simee-trace`, `simee-body`, `simee-plan`, `simee-recording`, `simee-a11y`, `simee-emu-proto`, `simee-apple-tooling` and `simee-prototype`; `simee-core` re-exports what moved below it.
- `wait_idle` (#2738) waits for the first frame after simee's own input on iOS and Android, so it no longer answers early; `SIMEE_CALL_TRACE` traces each call's time.
- On iOS, `a11y_tree` and `a11y_element` now read through simee's in-device accessibility helper (the one `observe` uses) instead of Apple's host-side AXPTranslator. Warm reads are faster on app screens, there is no 1 to 3 s translator load after a host boot, and the tree keeps the containers AXPTranslator folded away (more nodes, `source: "axserver"`, the application root has no label, some list items are `list_item` rather than `button`). `backend: "stock"` selects AXPTranslator, and `auto` falls back to it when the helper can't run.
- simee is licensed Apache-2.0 (#2807); `ondevice/android`, imported from AutoMobile, carries its NOTICE.
- `screenshot_compare` (#3146): on a dark-mode surface above black (CIELAB L* 10 to 18, such as iOS #1C1C1E) a region under one just-noticeable step is noise, so a faint tint there is the same screen; a card appearing on Android's dark surfaces (#121212 to #1E1E1E) is still a change. A luma pre-check keeps the color math off pixels far from black.

### Fixed

- Desktop headless captures (#2163): `--video`, `--frames`, `--out` and `--strip` wait for each frame's content before capturing it, so frame N of a recording's playback shows time N and two runs of the same script give identical frames.
- `audio_volume` (#2304) with a `level` that isn't a whole number says it is invalid and takes 0 to 100, instead of calling it missing.
- iOS CarPlay (#2304): `simee carplay <device> off` with CarPlay already off succeeds and no longer drives the session count negative; a device left with a negative count recovers on the next `on`.
- `simee exec --help` (#2304) prints exec's help; `exec <device> <program> --help` still passes `--help` to the program.
- MCP `shutdown`, `delete` and `erase` (#2304) of a device that doesn't exist report "no device matches" instead of asking for confirmation first.
- MCP `perf_retention` (#2304) with no limit named only reads the settings and no longer asks for confirmation.
- `simee thumbnail` (#2304) of a running device with no kept frame takes one instead of answering "no frame yet"; the result says whether the device is `running`.
- An AVD with no `hw.camera.back` or `hw.camera.front` key (every one `emu -create-avd` makes) now gets stock's defaults, an `emulated` back camera and no front, so the Camera app no longer crashes at launch; an explicit `none` still turns a camera off.
- iOS boot can't hang silently (#2380): the simulator service calls have a deadline, boot reports per-stage progress, and a timeout names the stage; a device stuck in Creating, Shutting Down or Unknown has a way out (#2381).
- iOS `create` prefers the runtime that runs the device type (#2854): a bare `27.2` no longer picks the iPhone Duo runtime.
- iOS `background_app {backend: native}` presses Home instead of failing with "`button` on iOS has one path"; iOS `kill {bundle_id}` signals the running app, as help says, instead of asking for `pid`; and the macOS release archives carry `ios-camera/`, so `camera_link` works on an iOS simulator from a downloaded simee (found by scripts/e2e-harness.sh).

## [0.4.0] - 2026-12-04

### Added

- `network` links (#427): `link {devices, kind: "network", ports?}` joins 2 to 16 devices of
  either platform. Android members' named ports are forwarded to the host (`net-forward`), and
  simulators, already on the host's network, need nothing.
- `export` records the device's links in the bundle's manifest as hints (kind, role, each peer's
  platform, name, form factor and system image or runtime), and `import` returns them as
  `relink_hints` without linking anything; `simee import` prints how to link again (#427).
- Linked devices are admitted as one unit (#427): `boot {companions}` with `admission` refuse or
  wait judges the whole group once and starts all of it or none, and `boot_many` keeps linked
  devices it lists together, phone first, and paces them as one unit.
- `devices` and `info` list each device's `links` (id, kind, its role, state and peers), and
  `devices_usage` rows carry their device's link ids, so a farm can sum a linked group (#427).
- Memory tools keep reports and graphs as artifacts: `save: true` on `mem_leaks`, `mem_vmmap`, `mem_meminfo` and iOS `mem_heap`, with `mem_artifacts`, `mem_artifact` and `mem_artifact_delete` to list, fetch and delete them (#686). All memory artifacts share one budget, `SIMEE_MEM_ARTIFACTS_GB` (4 GiB by default), and the oldest go first: hprof and memgraph dumps kept before this release count toward it, so the first save after upgrading can delete old dumps.
- Intel macOS builds (#240): the workspace compiles for `x86_64-apple-darwin`, CI lints it and
  links `simee` and `emu` on a hosted Intel runner (`lint-intel`), and releases carry an
  `x86_64-apple-darwin` archive. `emu` on an Intel Mac lists, creates and provisions AVDs, and
  says it can't boot one yet; it has no hypervisor backend there.
- Recordings carry a perf window and attachments (#1045): `perf/samples.jsonl` gets `frames.fps` and
  `frames.long` at 1 Hz while a take runs, then the perf store's points for any gap and for
  `cpu.pct` and `mem.footprint` at stop. `recording_attach` (`simee recording attach`) copies or
  hard-links a perf record's artifact or a file into `attachments/` with its range on the recording
  clock, and records the perf store commits during a recording of the same device (Perfetto and
  xctrace traces, `ui_updates`, heap dumps, memgraphs, budget breaches) are attached on their own.
- Environment effects in the desktop's 3D view (#1378): `environment` (API and MCP) sets, per device,
  a lit setting (the starter is `daylight`, with `time_of_day`, `weather`, `intensity`, `heading`,
  `coating`, `brightness` and `render_quality`) that the glass over the live screen reflects with
  Fresnel, sun glare that washes out contrast, rain and the hand's sway, at three quality levels
  with a frame-time HUD and a governor that holds 60 fps. The device's own frames are untouched.
- Highway drive (#1382): the `highway` environment puts a head unit or a phone in a mount inside a
  car. The road's vibration jitters the light, the curves sweep the sun across the glass, and the
  windshield shows a parallax road. At night the screen dims, the cabin's ambient light comes on and
  oncoming headlights flare; in the rain, wipers clear the windshield. Scenes `highway-day`,
  `highway-night`, `highway-rain` and `highway-mount`.
- Direct sunlight on the glass (#1379): the `sunlight` environment adds `cloud_cover`, `tilt`, `roll`
  and `polarized` to `environment`, a screen contrast ratio under the glare (in the API's answer and
  the 3D view's HUD), and polarized sunglasses that cut glare and dim the screen by its roll.
- Night city lights on the glass (#1380): the `night_city` environment mirrors streetlights, lit
  windows, neon signs and passing cars in the screen's glass as out-of-focus discs (the eye's own
  bokeh), dims the screen for the dark, and rates the screen against the street (`surround_ratio` in
  the API's answer, a line in the 3D view's HUD). Scenes `night-city`, `night-city-street`,
  `night-city-low` and `night-city-dim`.
- A forest hike (#1381): the `forest` environment lights the glass from under a leaf canopy, with
  sunflecks drifting over the screen as the user walks, a walking hand's sway, and the screen's
  contrast in shade and in a sunfleck (`shade_contrast_ratio`, `sunfleck_contrast_ratio`).
- Jogging on a trail (#1383): the `jogging` environment bobs and sways a phone in the hand or a watch
  on the wrist at the running cadence (`cadence`, `hold`), raises and turns the watch for a glance,
  passes the glass through the trees' shade, and draws the trail behind the device moving and
  motion-blurred while the screen stays sharp. `paused` and `motion_time` freeze any motion at a
  moment; the Look panel has Pause and Cadence.

### Changed

- **Breaking:** American spelling throughout. Output fields and values renamed: `pacing.cancelled`
  is `pacing.canceled` (`boot`, `boot_many` and the other admission-paced calls), `boot_many`'s
  `cancelled: true` is `canceled: true`, the `cancelled` progress phase is `canceled`, a
  `tooling_stage`, `tooling_apply`, `tooling_rollback` or `tooling_cleanup` item's `status:
  "cancelled"` is `"canceled"`, and errors from a canceled call start `canceled:` (`canceled:
  server shutting down` included). The Rust APIs `sim_api::call_cancelled` and
  `emu_sdk::Error::Cancelled` are `call_canceled` and `Error::Canceled`. Camera sources take
  `solid:gray`, and still take `solid:grey`. MCP's own names keep the spec's spelling: a
  canceled task's status is still `cancelled`, and `notifications/cancelled` is unchanged.
  `_typos.toml` now checks for `en-us`.

## [0.3.0] - 2026-12-01

### Added

- `park` and `unpark` (iOS, #653, #696, #786): a settled spare's processes under its `launchd_sim` stopped
  with SIGSTOP (never `launchd_sim`) and recorded by pid and start time, so it costs the host
  about nothing; `unpark` continues them and waits until the device answers. `simee serve` and
  `simee mcp` stop jobs started while parked every 5 s, a device method that needs the device
  running unparks it first (`unparked: true`) while `info`, `processes`, `screen` and `screenshot`
  answer parked (`parked: true`), MCP resources, subscriptions and confirmations never unpark, a
  park is refused while a call on the device runs in the same process, `devices` shows `parked`
  and `parked_since`, a stale ledger never reports parked, and `boot_many {park_spare}` parks the
  last n devices once they settle.
- simee's mark, a cut emerald, drawn from one description in `sim_core::mark` (its cut, light,
  colors and motion states): the macOS app icon (`.icns`), favicon, menu bar template, PNGs and
  SVGs in `assets/brand/` (`scripts/brand.sh` redraws them), and in the desktop window the
  activity indicator beside a running job, each device's state in the list and the empty stage.
  `scripts/desktop-app.sh` bundles the window as `simee.app` with its icon, the iOS camera shim
  and the camera and microphone usage descriptions, signed (#309, #854, #932).
- Recording (#1040, #1034-#1039, #1042, #1044, #1046-#1050, #1052, #1064, #1068, #1069, #1214, #1224,
  #1255): `record_start`, `record_stop`, `record_status` and `record_mark` (`simee record mark
  <id>`) capture a device's video (H.264 segments, then a background VP9 and Opus WebM transcode
  when the host has ffmpeg), input and device events, logcat or unified-log lines, the capture
  proxy's network flows and performance samples on one monotonic clock. `recordings`,
  `recording` and `recording_delete` list, read and remove them; `recording_events` pages one
  track (with `q`, `from_ns`, `to_ns`, `reverse` and a cursor) and `recording_frame` reads a frame;
  `recording_export` writes a HAR 1.2 or a Perfetto trace, at most 100000 rows per track, refusing a
  live recording. An owner process, a quota and a startup scan keep recordings consistent across
  processes.
- iOS: `ui_updates` reads SwiftUI view body evaluations from AttributeGraph's own trace and
  Instruments' SwiftUI template through xctrace, one window per app across processes, and
  `keep_trace` keeps the raw `.ag-trace` or `.trace` with the window's record (#724, #742, #775,
  #789).
- Android: `ui_updates` counts recompositions and skips per composable through simee's own
  JVMTI agent in the app's runtime, reads Compose's trace sections from a Perfetto capture, reads
  R8-minified apps through their `mapping.txt`, says why a views app measures zero, and records
  each window as a performance record (#721, #722, #730, #743, #747).
- A performance store and in-depth records: `perf_*` methods and `simee perf`, with Gorilla-style
  blocks, tiers and retention (#664), an always-on frame monitor counted on the host and a
  framerate HUD on the device canvas (#665, #667), `perf_check` budgets, baselines and
  regression checks (#670), and `simee serve` host load per CPU beside each device's series (#855).
  The sampler in `simee serve` is opt-in through `SIMEE_PERF_SAMPLE` (#1248).
- Per-app CPU and memory (#666): `devices_usage` rows of an iOS simulator gain `apps`, and the
  sampler under `SIMEE_PERF_SAMPLE` records each device's and each app's `cpu.pct`, `mem.footprint`
  and `energy.w` (Android apps read from the guest's `/proc`, CPU and memory); `perf_series` takes
  `app`.
- Network inspection: an HTTPS inspector whose per-host simee CA is added to iOS and to
  Android's user store, so Chrome trusts it; it is in default builds (#182, #714, #873);
  `network_har` exports inspected requests as HAR 1.2 (#710, #852); mock rules answer, delay and
  rewrite HTTP/1.1 and HTTP/2 requests (#708); breakpoints hold, edit and release requests and
  responses (#709); `network_replay` sends a captured request again through the device's proxy
  (#648); the feed is an MCP resource subscription that notifies only on new flows and survives
  a proxy restart (#711, #1187, #1200, #1275, #1292, #1296); `connections` reports bytes and open
  time per socket, and for iOS the time from NetworkStatistics (#649, #1188).
- Certificates: `certs` lists, installs and removes a device's trusted CAs on iOS and Android,
  and the desktop has a Certificates pane (#685, #898).
- Android device controls with the iOS shapes: `processes`, `kill` and `exec` (#414), app files
  (`containers`, `ls`, `read`, `write`, `rm`, `du`, `clear_container`, #413), network shaping,
  state, `connections` and traffic (#416), `settle`, `profile` and `device_types` (#420),
  `audio_state`, `audio_volume` and `audio_mute` (#417), `push`, `notify` and `biometric` (#419),
  `erase`, status bar overrides, contrast, hardware keyboard and memory warning (#418), and typed
  console controls `battery`, `cellular`, `phone_call`, `sms`, `sensor` and `shake` (#160).
  `reset_keychain` is refused with the reason.
- Android memory: the iOS memory tools' counterparts (smaps, `dumpsys meminfo`, `--unreachable`,
  `am dumpheap`), heap dumps kept as artifacts, and retained sizes and dominators from an hprof's
  object graph (#415, #700, #702).
- Boot admission: `admission_check` and a verdict with numbers on `boot`, `boot_many`, `create`
  and `clone`, with refuse and wait modes; a booted device's guest RAM is counted once (#275,
  #341, #1004, #1014, #1016, #1101, #1106). The desktop asks before a boot that is held or backed
  off (#374). `farm_status` and boots that queue in order across processes, with an optional
  ceiling (#207, #798).
- Streaming: `stream_start`, `stream_status`, `stream_stop` and `streams` publish device video over
  WHIP with leases and optional viewer input over a `simee-input` data channel, and
  `simee stream start|status|stop|list|watch` drives them through a running server; the answers
  carry the WHEP URL, and a server that refuses the data channel gets one retry without it
  (#264, #266, #271, #381, #1154). H.264 encodes on Linux through OpenH264 (#263).
- Cameras: `camera_sources`, `camera_link`, `camera_unlink` and `camera_links` link a source (host
  webcam, virtual camera, synthetic source, a video file, or another device's screen as
  `device:`) to an Android camera through the goldfish HAL, or to an iOS app or the whole
  device through an injected shim that gets the IOSurface over Mach. Links persist per device,
  and are reapplied on boot. On Linux: V4L2 capture and video files (#320-#325, #335, #348,
  #357, #375, #391, #679, #680, #682, #1269).
- MCP: Streamable HTTP with auth on by default, TLS through rustls, an OAuth resource server
  with offline JWT access-token checks, `simee mcp install` for client setup, resources and
  subscriptions for devices, screens, logs, processes and preferences, prompts for five
  workflows, and real progress, cancellation and partial results for long calls (#290, #291,
  #293, #295, #297, #338, #392, #434, #785, #1146).
- MCP safety for agents: confirmations, a device and tool policy, an audit log
  (`SIMEE_MCP_AUDIT_DIR` moves it), and a drain on SIGINT and SIGTERM (#294, #388, #462, #928).
- Pairing and links: Apple Watch and iPhone (`link`, `unlink`, `links`, `link_status`, #423); Wear
  OS pairs, including account-free pairing on rooted `google_apis` phones, kept in both AVDs
  and rebuilt on boot (#443-#445, #1230, #1237, #1263); headsets and phones (#535); Android Auto
  through Google's Desktop Head Unit, `car_start` and `car_stop` (#437). `boot {companions}`
  boots linked devices in dependency order (#1190).
- `vision` API, CLI and MCP surface for visionOS, with gaze, pinch and camera (#1134, #1155).
- `tooling_inventory`, `tooling_policy` and `tooling_pin`: the Android SDK and Apple toolchain
  inventory, an update check against the SDK manifests, approved changes only, staged apply and
  rollback, and a dry-run-first cleanup with plan tokens, image compaction and per-device
  deletion (#859-#865, #868, #876, #1006, #1078, #1093, #1157).
- iOS: `screenshot` takes `scale`, `max_size` and JPEG on both platforms (#200). `wait_idle` and
  screenshot caching by seed (#114). Any Unicode text types through the pasteboard, and Android
  `type_text` pastes non-ASCII text (#1120, #1121). Custom device sets (`--set`) so simee boots
  headless while Simulator.app runs (#409). An `automobile` launchd profile (AutoMobile's
  default: wallpaper, widgets and Live Activities off) (#871). Devices export and import as
  portable bundles (#421). The Xcode 27 CarPlay display renders through a 720x480 TVOut and a
  shim (#831, #1024).
- iOS and Android: `rename` a device with validation (#278, #608); `list` says which emulator
  runs each Android device (#833); an adb serial (`emulator-<port>`) resolves to its running AVD
  (#919); `SIMEE_EMU_PORTS` sets the console-port range (#658); Android's `package` is an alias
  of `bundle_id` (#805).
- `emu`: a Hypervisor-free Linux path with KVM on arm64 and x86_64 and a container backend
  (Redroid-style) with its own network namespace (#54, #210, #402, #432, #433, #469); a virtio
  Wi-Fi access point, off by default (#836); `net-segment`, one L2 segment between linked devices
  (#539); packet loss in the NAT for `network_shape {loss_pct}` (#499); a virtio-balloon with
  free page reporting and a `memory` method (#197, #776, #922, #997, #1119, #1168); reference-RIL
  data calls, so API 31-35 have cellular data (#1062); `-prop`, `-debug-boot`,
  `-sensors-on-change` and a host-side capture tap on virtio-snd (#204, #424, #497, #1230);
  XR pointer clicks (#1137); `-gpu metal` shares IOSurfaces instead of reading pixels back
  (#356); an x86 machine model and an `emu-whpx` skeleton for Windows (#247, #1236).
- Windows: the workspace builds for `x86_64-pc-windows-msvc`, the API runs over a named pipe
  only its owner can open and a client refuses a pipe another account owns, SDK and AVD homes
  and `.exe` lookup follow the host's rules, and children stop through the console (#244-#246,
  #644, #687, #1145).
- Desktop: the right sidebar hosts panes (Logs, Network, Camera, Certificates, Tooling,
  Resources) behind an animated tab bar; a data-driven tool registry with reorderable,
  hideable sections, favorites and a command palette (⌘⇧P); a step-by-step New device window;
  per-device jobs; pop any device out into its own window (⌘⇧O); ⌘S slides up a screenshot
  preview you can drag; dev overlays (grid, safe area, snapping ruler, pixel magnifier with
  color picks and WCAG contrast, #190); a versioned settings file for panes, frames and the
  last device; a fuzzy device list with collapsible groups and boot on click; SIGINT and
  SIGTERM quit like ⌘Q; `SIMEE_SET` and `SIMEE_ANDROID_SERIALS` scope the list; a mock editor and
  Run button in the Network pane; and a Duo hinge slider that streams angles (#154, #190, #276,
  #277, #279, #280, #286, #324, #361, #553, #554, #565, #662, #706, #707, #708, #835, #1194,
  #1261).
- Desktop 3D view (Rune's Metal backend, the default): realistic device bodies, XR headsets and
  AI glasses, car head units, TVs on a stand, watch straps, an iPhone beside its CarPlay head
  unit, the Pixel 9 Pro's three lenses, one fold for every foldable, and taps, swipes and drags
  on the drawn screen that reach the device (#193, #1220, #501-#506, #515, #590, #625, #655).
- iPhone Duo: folds like the real device (SpringBoard's timing, laptop and tent postures, the
  angle it ended at), continuous hinge angles through `fold {angle, continuous:true}`, and posture
  boundaries that follow SpringBoard (#880, #883, #887, #897, #952, #1193, #1284).
- `simee-bundle` imports resolve link targets through the bundle (#572).
- Cloud: standard cloud briefs and `simee cloud-environment` setup script (#529).
- The website: simee.dev with a live emu vs SDK emulator demo, light and dark themes, and
  Benchmarks, Debugging and Limitations pages (#333, #343).

### Changed

- **Breaking:** the desktop's default layout is now the rail, with the device list and panes
  in the window (#281, #1266). Three layouts can be tried with `SIMEE_LAYOUT` (#1249).
- **Breaking:** `recording_export` refuses `redact: false`; ask with `reveal`, which a read-only
  MCP client can't do and everyone else confirms (#1069).
- **Breaking:** `defaults_read` and `defaults_write` are deprecated and removed in the next
  release: use `prefs_read` and `prefs_write`. A deprecated method's reply carries a warning
  (#177, #1022, #1028, #1061).
- **Breaking:** a bare `rotate` turns from the device's own orientation, not simee's cache, and
  iOS `screenshot` and every coordinate input are upright in any orientation, the Duo's inner
  screen included (#810, #913, #899, #943, #949, #1173).
- **Breaking:** `camera_link` and `camera_links` resolve a `device:` source by its kind and id:
  bare UDIDs are simulators, a bare name both kinds answer to is refused at open, and
  `android:` links need an exact AVD id (#1269, #1272).
- **Breaking:** `network_flows` carries `proxy_id`, and `seq` begins again when the proxy
  restarts; an MCP feed that restarts announces `_meta.reset`, an aged-out cursor does not (#1296, #1292).
- **Breaking:** Android `-gpu swiftshader` is refused on macOS hosts, and a config's SwiftShader
  falls back to lavapipe with a notice (#397, #400).
- MCP: every `tools/list` stays inside its token budget in the default `core` toolset; a
  confirmation names a CA's subject, SHA-256 and store; `cert_remove` says a prefix is a prefix
  (#610, #614, #885, #898, #917).
- `simee serve`'s performance sampler and host sampling run only while someone reads, so an
  idle server costs nothing (#472, #478, #1248).
- Persistent Android disks sync once when the machine stops, whatever `-disk-cache` says, and
  `emu` drains the logcat spool and exits with `_exit` after dropping the advertisement and display
  socket (#388, #829, #933, #967, #980).
- `emu` rewrites its running-instance advertisement while it runs and launches as `<dir>/emulator/emu`,
  so a cleaned `TemporaryItems` or stock's `-grpc` sweep doesn't hide the device; stock 37's
  advertisements find stock instances (#832, #927, #984, #985).
- Android API 34 guests default to MoltenVK again, and API 35 stays on KosmicKrisp (#412, #495).
- A device's `rotate` reads display 0, answers within 3 s, and says when the guest stayed upright
  (#582, #593, #612).
- An over-long socket path is refused everywhere with the reason, and the desktop falls back to
  a short hashed path in `/tmp` (#725, #1206, #1227).
- The iPhone Duo is iOS's foldable: `form_factors` lists (iOS, foldable) as supported with the
  Duo's reference profile (2853×2007 unfolded, 1398×2034 folded, @3x), its devices and device type
  report `form_factor: foldable`, and `create --form-factor foldable` takes an iPhone Duo. Rotation,
  CarPlay's form factor check and the desktop's edge gestures treat it as the iPhone it is.

### Fixed

- `simee-rtc` on macOS: a WHIP server that replies and then resets the connection (an early
  error, or a request body it didn't read) no longer fails the request with "Invalid argument";
  its reply is read (#345).
- iOS falls back to an installed Xcode when the `xcode-select` Xcode is missing, and the
  not-found hint names the best installed one (#875, #909).
- iOS `prefs` hears in-app `UserDefaults` writes as `cfprefsd` announces them, not at its next flush
  (#235).
- Profile `undo` restores what was there before, in one result shape on every runtime (#878).
- CarPlay: the CarPlay screen renders after `enableCarPlay` follows the StarkConfig, `off`
  kills CarPlayApp without a SIGTERM-timeout report, a refused kill is reported, an iPad is
  refused before any shim, and the iOS 27 shim is injected before the display attaches (#831,
  #1023, #1033, #1083, #1084, #1180).
- iOS: a launch that SpringBoard refuses as being updated (LaunchServicesDataMismatch) says a reboot clears it (#339).
- `type` on iOS types even when `pbinfo` fails and reports every type a restore drops (#1174).
- Android: a CA list or record from an earlier boot never unmounts a store (#888); a quick stop
  keeps `profile`'s package disables (#551); a stock emulator run with `-read-only` is found
  among the host's qemus (#822); an `emulator-<port>` serial resolves (#919).
- `emu`: the balloon serves buffers queued before DRIVER_OK, so guest stats arrive (#914, #921);
  the console token file exists before the port binds (#900); software mode's QEMU dies with
  `emu` (#967); a Metal present gate refuses any GPU when the Mac is a VM (#356).
- Wear OS: failed `pm path` calls surface, the Play services upgrade is waited for before the second
  flag broadcast, and a `google_apis` LicenseChecker stub is not taken for the Play Store (#1230,
  #1282, #1283).
- Desktop: the 3D face is no longer black at first toggle or mid-fold (#896, #954); a hidden
  window drops its frame watch and shows its newest frame when it returns (#205, #567); an iOS
  device turns in the window however it was rotated (#800, #912); a landscape phone's first fit
  holds to the display (#809); a dropped late prefs answer no longer stops the current feed
  (#825); the New device sheet selects its suggested name on focus (#660); every window streams
  its own device's logcat (#656).
- Streams: a lost turn is reported and the turns thread restarts after a panic (#988, #999).
- MCP: a session's request is settled before its reply, a progress can no longer follow its
  call's response, and OAuth key reloads fail closed (#313, #552, #1164).
- Links: a booted member gets its dropped `net-forward` forwards back on the saved host port, a taken
  port reports broken, and a lock timeout keeps the records already unlinked (#535, #1018,
  #1148, #1163).

### Security

- The MCP policy judges what a call really touches: a named device in the call's device set
  (#549), a camera source as `sim-api` resolves it, without the call's platform and by AVD id
  (#1219, #1225, #1247, #1252), `boot {companions}` by device rather than link, with a failed main
  device undoing its companions (#1199, #1208, #1212), and every secret-bearing call through
  `reveals_secrets` (#986).
- `recording_frame` no longer writes host paths over MCP (#1218, #1222), and a camera link saves
  the resolved identity and kind of every `device:` source, so the device the policy approved is
  the one the feed opens, even when an AVD is named after a simulator's UDID (#1264, #1268, #1269,
  #1271, #1272).
- MCP OAuth access tokens must be typed `at+jwt` and key reloads fail closed (#1164); the HTTP
  transport resists slow clients, request smuggling and token-file tricks (#290).
- `network_har`, `network_flows` and `inspect` redact credential headers and secret query values
  by default, and `network_har` is a destructive tool that streams into its file (#852, #963,
  #981, #729, #752).
- Destructive perf-store tools need confirmation and oversized records are refused (#727).

## [0.2.0] - 2026-11-27

### Added

- `simee-host`, a new crate: a `host_health` method reporting load, memory pressure, thermal
  state, power source and the host's power preferences, with an admit/hold/backoff verdict
  (#273); and `devices_usage`, which attributes CPU, memory, I/O and energy to every running
  device and to simee itself (#274).
- `simee-rtc`, a new crate: a WebRTC publisher written in Rust on str0m that sends H.264 over
  WHIP, and feeds PLI and bitrate requests back to the encoder (#264).
- `simee-encode`, a new crate: an H.264 encoder on macOS VideoToolbox that takes device frames
  directly. iOS frames are encoded with no copy, and Android frames are copied once. Encoding is
  paced by the device's own frames, keyframes are sent on request, and output is Annex B (#263;
  there is no Linux encoder yet).
- macOS support matrix: each feature has a minimum macOS version, simee gives a clear error below
  it, and `simee doctor` reports where the host stands (#238).
- Desktop: orbit, pan and zoom the 3D device view, a 1:1 face-on view, saved views, and flip and
  rotate, all eased (#155).

### Changed

- MCP: every tool declares an output schema, returns `structuredContent`, and carries
  annotations taken from sim-api's catalog. Tools are grouped into toolsets: the default `core`
  set serves 22 tools, and `SIMEE_MCP_TOOLSETS=all` restores the full list. `processes`, `logs`,
  `connections` and `devices_usage` take `limit` and `cursor` for paging. Every default the
  schemas advertise now matches what the server does when the key is omitted (#292, #223).
- `emu` no longer refuses to load on macOS versions before 26 (#238).

### Fixed

- `contrast_check`: a card's drop shadow no longer hides failing text inside the card (#233).
- Android: two screenshots of one device taken at the same moment no longer overwrite each
  other's temporary file (#311).

## [0.1.0] - 2026-11-27

The first release: iOS simulator and Android emulator devices from one Rust core, published to
crates.io as `simee` (the CLI), `simee-emu` (the Android emulator) and the `simee-*` library
crates they are built from.

### Added

- `simee`, one CLI, JSON-lines socket API (`simee serve`) and MCP server (`simee mcp`) for both
  platforms: create, boot, shut down and delete devices, install and launch apps, screenshots and
  frame streams, touch, keys, buttons and text input, rotation and form factors (phones, tablets,
  foldables, watches, TVs, cars, XR), network shaping without root, per-device audio capture,
  processes, sockets, app containers and preferences, and memory tools.
- iOS: devices driven through the host's simulator service directly, headless, with no
  Simulator.app window; Xcode 26 and 27.
- Android: `emu`, simee's own emulator on Hypervisor.framework (Apple silicon) that boots
  unmodified SDK system images with the stock board, ports, console and `adb`, provisions images
  without Java (`emu -provision`), and runs on Linux in software mode (QEMU's TCG with emu's
  devices) where there is no KVM.
- A desktop window (Rune) for live, interactive devices of both platforms (built from `desktop/`,
  not published to crates.io).
