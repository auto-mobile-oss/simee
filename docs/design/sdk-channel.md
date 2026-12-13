# sdk-channel: the AutoMobile SDK's channel, with simee as its host end

Issue [#2478](https://github.com/auto-mobile-oss/simee/issues/2478), part of #2422. It replaces
item 7 of [automobile-observe.md](../automobile-observe.md) ("Design a socket channel for the
AutoMobile SDK"). The receivers and methods are #2479 (Android), #2480 (iOS), #2481 (`sdk_events`)
and #2482 (`sdk_request`); "Changes to the child issues" lists what this design changes in each.

Owner decision (2026-12-08): port only the parts of AutoMobile's SDKs that cannot work without code
in the app. simee shapes, watches and mocks the network itself, and reads and writes preferences and
databases from the host, so none of those go through an SDK. The audit below sorts every SDK feature
by that rule, and the channel carries only what it keeps.

Sources read: the Android SDK and protocol as imported into `ondevice/android/auto-mobile-sdk` and
`ondevice/android/protocol` (AutoMobile `c3d9a7e`, [UPSTREAM.md](../../ondevice/android/UPSTREAM.md)),
and AutoMobile's iOS SDK at `8378261` (`ios/auto-mobile-sdk`, `ios/sdk-wire`,
`ios/sdk-port-contract.json`). Paths in the tables are relative to those directories.

## How the SDKs talk today

| | Android | iOS (simulator) |
| --- | --- | --- |
| Events to the host | Broadcasts to CtrlProxy: `dev.jasonpearson.automobile.sdk.EVENT_BATCH` (ordered, with a batch id and result codes 1000 accepted, 1001 queue full, 1002 invalid; `SdkEventBatchBroadcastContract.kt`), `...sdk.ANR`, `...sdk.CRASH`, `...sdk.HANDLED_EXCEPTION`, `...sdk.NAVIGATION_EVENT`. CtrlProxy relays them over its WebSocket. | HTTP `POST /sdk-events` to the XCUITest runner, found by probing `localhost:8765..8796` for a `/health` whose `deviceId` is this simulator (`Events/CtrlProxyEndpointResolver.swift`). |
| Requests to the app | Broadcasts the SDK registers for (network mock rules, error simulation, biometric override, recomposition and frame-metrics control, notification post), guarded by CtrlProxy's signature permission; content providers the app ships (`<pkg>.automobile.sharedprefs`, `.keystore`, the database inspector, capabilities). | An HTTP server in the app (`ViewHierarchy/SdkHierarchyServer.swift`) on a per-UDID port (FNV-1a of the UDID into 40000-40999, 8 probes; `sdk-wire/.../SdkSimulatorPort.swift`, pinned by `sdk-port-contract.json`), plus 8766. Routes in `sdk-wire/.../SdkRoute.swift`. |
| Auth | Android permissions: the signature permission on the SDK's receivers, CtrlProxy's package visibility. | None: any local process can reach the app's server. |

Both need a second program on the device (CtrlProxy or the runner). With neither installed, the
events go nowhere.

## Audit: what is ported and what is dropped

**In-app only** features are ported to the SDK in `ondevice/` and carried by the channel. **Host
possible** features are dropped from the SDK: a simee method covers them, or the row names the issue
that will. "Unfiled" means an issue is still to be filed (listed under "Changes to the child
issues").

| Feature | Android SDK | iOS SDK | Verdict | simee instead, or where it goes |
| --- | --- | --- | --- | --- |
| Navigation events (Navigation component, Compose Navigation, Navigation 3, Circuit, deep links; SwiftUI and UIKit) | `NavigationListener.kt`, `adapters/`, `navigation` event | `Navigation/`, `navigation` event | in-app only | `sdk_events` (#2481) |
| Screen identity (`setCurrentScreen`, the screen behind each navigation event and hierarchy) | `AutoMobileSDK.setCurrentScreen` | `Navigation/NavigationIdentity.swift`, `screenIdentity` | in-app only | `sdk_request` kind `screen_identity` (#2482); also on each navigation event |
| Session, breadcrumbs, user id, tags, tenant, custom events | `session/`, `breadcrumbs/`, `recordCustomEvent` | `Session/`, `Breadcrumbs/` | in-app only | fields of every event's envelope (#2481) |
| Handled exceptions | `failures/AutoMobileFailures.kt` | `Failures/` | in-app only | `sdk_events` (#2481) |
| Crashes, with the app's breadcrumbs and screen | `crashes/AutoMobileCrashes.kt` | `Crashes/` | in-app only | `sdk_events` (#2481); the system's report stays in `crash_reports` |
| ANRs (Android watchdog) and hangs (iOS) | `anr/AutoMobileAnr.kt` | `Hangs/AutoMobileHangs.swift` | in-app only | `sdk_events` (#2481), sent ahead of other batches; the system's view stays in `crash_reports` (Android) and `hang_watch` (iOS) |
| Which view handled a touch, from any input source | `interaction/AutoMobileClickTracker.kt` | `Interaction/AutoMobileInteractionTracker.swift` | in-app only | `sdk_events` kind `interaction` (#2481) |
| Notification actions the user picked | `notification_action` event | `notification_action` event | in-app only | `sdk_events` (#2481) |
| App-defined capabilities and capture policy | `capabilities/SdkCapabilities.kt` | `sdk-wire/.../CapabilityWireModels.swift` | in-app only | the `hello` message and `sdk_capabilities` (#2482). The ids `network.capture`, `network.control`, `storage.read` and `storage.mutation` are no longer SDK features |
| Host triggers into app modules (biometrics, Messages, CallKit) | none | `Triggers/` (`POST /trigger`) | in-app only | `sdk_request` kind `trigger` (#2482) |
| App-registered observation bridge (snapshot, actions) | none | `Observation/` (`/observation/*`) | in-app only | `sdk_request` kinds `observation.snapshot`, `observation.action` (#2482) |
| WebView DOM snapshot and actions | none | `WebKit/` (`/webview/*`) | in-app only | `sdk_request` kinds `webview.snapshot`, `webview.action` (#2482) |
| Car app and CarPlay template trees, and template actions | `carapp/` (read through a content provider) | `CarPlay/` (`/carplay/*`) | in-app only: the tree exists only in the app; the host sees pixels | `sdk_request` kinds `car.templates`, `car.action` (#2482, unfiled there) |
| Accessibility focus and magic tap | none | `ViewHierarchy/SdkAccessibilityFocus.swift`, `SdkMagicTap.swift` | in-app only: UIAccessibility calls in the app's process | `sdk_request` kinds `accessibility.focus`, `accessibility.magic_tap` (#2482, unfiled there) |
| Keystore test scopes and reset | `keystore/KeystoreTestState.kt`, `<pkg>.automobile.keystore` | none | in-app only: keys belong to the app's uid | #2517 (`sdk_request` kind `keystore.reset` when the app declares scopes) |
| The event pipeline: buffer, back pressure, retry, disk persistence and replay, drop counter | `events/`, `persistence/` | `Events/`, `Persistence/` | in-app only | the SDK end of this channel |
| View hierarchy, window classes, safe-area insets, `view_hierarchy` events | CtrlProxy, not the SDK | `ViewHierarchy/` (`/hierarchy`) | host possible | `observe`, `watch`, `safe_area` |
| Highlight overlays | CtrlProxy | `/highlight` | host possible | drawn on the host over frames ([automobile-observe.md](../automobile-observe.md)) |
| Network capture: requests, headers, bodies | `network/AutoMobileNetworkInterceptor.kt`, `NetworkBodyCapture.kt` | `Network/NetworkCaptureRecorder.swift` | host possible | `network_inspect`, `network_flows`, `network_har` |
| WebSocket frames | `network/AutoMobileWebSocket*.kt` | `websocket_frame` events | host possible | built (#3202): `network_inspect` decodes the frames after a `101` into the flow's `ws_frames` (`sim-netshape/src/ws.rs`), `ws://` and `wss://`; the flow is logged at the upgrade and its frames are readable while the socket is open (`network_flows` `seq` + `frames_after`); WebSocket over HTTP/2 (RFC 8441) is not decoded |
| Network mock rules, error simulation, fault rules | `network/NetworkMockRuleStore.kt` (broadcasts) | `/network/mock`, `/network/error-simulation`, `/network/fault-rules` | host possible | `network_mock`, `network_breakpoints`, `network_shape`, `connectivity` |
| SharedPreferences, DataStore, UserDefaults: read, write, change events | `storage/` | `Storage/UserDefaults*.swift`, `/preferences`, `storage_changed` | host possible | `prefs_*`, `prefs` watch |
| Databases: SQLite, Room, Core Data | `database/` | `Storage/DatabaseInspector.swift`, `/db/*` | host possible: Room's and Core Data's stores are SQLite files | `db_*`, `db` watch; #2518 for Core Data entities. A custom non-SQLite `DatabaseDriver` loses inspection (accepted by the owner decision) |
| Keychain item deletion | none | `/keychain/delete` | host possible | `reset_keychain`; single items #2518 |
| Frame metrics | `FrameMetricsCollector.kt` | `Frames/` | host possible | `frames`, `frame_stats`, `perf_series` |
| Recomposition and SwiftUI body counts | `RecompositionTracker.kt`, `ComposeObservableApi.kt` | `ViewBody/` | host possible | `ui_updates` |
| Logs | `logging/AutoMobileLog.kt` | `Logging/AutoMobileLog.swift` | host possible: they go to logcat and the unified log | `logs` |
| Lifecycle and OS state: foreground, connectivity, battery, screen | `os/AutoMobileOsEvents.kt` | `OsEvents/AutoMobileOsEvents.swift` | host possible | `app_state`, `wait_for_app_state`, `connectivity`, `battery` |
| System broadcasts and notifications the app received | `os/AutoMobileBroadcastInterceptor.kt` (curated set, key names only) | `OsEvents/AutoMobileNotificationObserver.swift` | host possible: simee causes them | `intent`, `app_state`; no issue |
| Posting a local notification | `AutoMobileNotifications.kt` | `Notifications/` | host possible | `push`, `notify` |
| Biometric result override | `biometrics/AutoMobileBiometrics.kt` | (trigger above) | host possible on Android | `biometric` (the console's fingerprint; lockout by failing, cancel by Back) |
| Configuration overrides in tests | `testing/ConfigurationOverrideHelper.kt` | none | host possible | `locale`, `appearance`, `display_density`, `accessibility` |

What moves to `ondevice/` is the in-app-only rows: navigation and screen identity, the event
envelope, failures, crashes, ANRs and hangs, interaction, notification actions, capabilities,
triggers, observation, WebView, car templates, accessibility focus and magic tap, keystore scopes,
and the pipeline. The other modules stay in AutoMobile's SDKs for AutoMobile's own hosts.

## The channel

One connection per app process. **The app dials the host; simee listens.** The app runs no server,
so there is no port to collide on (the iOS SDK's per-UDID probing and its 8766 fallback go away),
and both platforms use the same messages over the same framing. Requests to the app travel back over
the connection the app opened.

### Arming and discovery

simee arms the channel for one app on one device by writing a channel file into the app's private
data, and disarms it by removing the file:

- Android: `files/simee/sdk-channel.json` in the app's data directory, written with `run-as` for a
  debuggable app, or as root (the SDK is for debug builds, so `run-as` is the usual path).
- iOS simulator: `Library/Application Support/simee/sdk-channel.json` in the app's data container,
  a host directory simee writes directly.

```json
{"v": 1, "device": "<udid or emulator-5554>", "token": "<32 random bytes, hex>",
 "endpoints": [{"host": "10.0.2.2", "port": 41000}, {"host": "127.0.0.1", "port": 41003}]}
```

The SDK reads the file at start and again before each reconnect, so arming after launch works. With
no file the SDK opens nothing and keeps its events in its bounded buffer and on disk, as it does
today with no CtrlProxy. simee arms on the first `sdk_events` or `sdk_request` for a bundle, or at
`launch` with `sdk: true` (a new `launch` parameter, #2479 and #2480), and writes the file again when it installs or clears that app. Another
tool clearing the app's data disarms it until the next arm. The file is why the token works: only the
app's uid (Android) or the user's own processes (iOS) can read it.

Endpoints, tried in order until one answers `welcome`:

| Device | Endpoint | `backend_used` | How it reaches simee |
| --- | --- | --- | --- |
| emu AVD | `10.0.2.2:41000` | `native` | emu's NAT sends guest connections to that one address and port to `<avd>/simee/sdk.sock` instead of the host's loopback. No adb. Listed only for emu devices |
| any Android (emu, stock emulator, phone) | `127.0.0.1:<device port>` | `stock` | `adb reverse tcp:<device port> tcp:<host port>` through `port_reverse`; simee picks a device port in 41001-41999 that no reverse already holds |
| iOS simulator | `127.0.0.1:<host port>` | `native` | the simulator shares the host's network: simee listens on an ephemeral loopback port and writes it. There is no stock tool for this, so `backend: stock` answers `unsupported` |
| physical iOS | none | | not covered: needs the runner's tunnel or a devicectl path; a follow-up of #2480 |

`sdk-port-contract.json` is not used: discovery is the channel file. That contract stays AutoMobile's
and pins its runner-era SDK server. An old SDK binding a per-UDID port can't conflict with simee's
ephemeral listener.

The listener lives in the serving simee process (`sim-api`). When that process exits, the file's
endpoints go stale; the SDK reconnects with backoff, and the next serving process re-arms with a new
token and port.

### Framing and messages

Newline-delimited JSON, UTF-8, one compact object per line, each with `t` (its type). A line is at
most 1 MiB, except `res`, which may be up to 4 MiB. A longer line ends the connection with
`bye {"reason": "line_too_long"}`. A receiver ignores a `t` it doesn't know, and an event type it
doesn't know is kept as raw JSON, so a newer SDK never loses fields on an older simee.

| `t` | Direction | Fields | Meaning |
| --- | --- | --- | --- |
| `hello` | app to host | `v` (versions it speaks), `token`, `bundle_id`, `pid`, `process`, `sdk` (`platform`, `version`), `capabilities` (the capability document), `pending` (batches kept on disk) | First line. Sent within 2 s of connect, or simee closes |
| `welcome` | host to app | `v` (the chosen version), `device`, `window` (unacked batches allowed, default 4), `max_requests` (default 8) | Accepted |
| `refused` | host to app | `reason`: `bad_token`, `unknown_bundle`, `version`, `busy` | Closed. On `bad_token` the SDK re-reads the file before retrying |
| `batch` | app to host | `id` (stable across retries and replay), `urgent` (ANR, hang, crash), `events` | AutoMobile's event JSON as it is today: `protocol/SdkEvent.kt` on Android, `Events/SdkEvent.swift` on iOS |
| `ack` | host to app | `id`, `result`: `accepted`, `queue_full`, `invalid` | The broadcast contract's 1000, 1001 and 1002. `accepted` means stored in simee's event log, and is idempotent per `id` |
| `capabilities` | app to host | the capability document | A registration or policy change after `hello` |
| `req` | host to app | `id`, `kind`, `payload`, `deadline_ms` | A request from `sdk_request` (#2482) |
| `res` | app to host | `id`, `ok`, `body`, or `error` (`code`, `message`) | Codes: `unknown_kind`, `not_registered`, `invalid_payload`, `failed`, `busy`, `timeout` |
| `ping`, `pong` | either | `n` | Every 15 s when idle. Three missed `pong`s close the connection |
| `bye` | either | `reason` | About to close |

Request kinds (#2482) are exactly the in-app-only rows: `capabilities`, `screen_identity`, `trigger`,
`observation.snapshot`, `observation.action`, `webview.snapshot`, `webview.action`, `car.templates`,
`car.action`, `accessibility.focus`, `accessibility.magic_tap`, and `keystore.reset` with #2517.
`sim-core` validates kinds and payload shapes before anything is sent.

`sim_core::sdk_channel` (#3322) is that validation. Every payload is an object, and these string
fields are required: `trigger` (`trigger`), `observation.action` and `car.action` (`action`),
`webview.snapshot` (`webview`), `webview.action` (`webview`, `action`), `accessibility.focus` (`id`)
and `keystore.reset` (`scope`). An app-defined capability id (1-128 of `a-z`, `0-9`, `.`, `_`, `-`) is
a `Custom` kind with any object payload; `network.capture`, `network.control`, `storage.read` and
`storage.mutation` are refused, since the host serves them. Events #2481 drops decode to `Dropped`
(only the `type` is read), and `interaction`, `hang` and custom events stay raw until #2481 models
them.

### `sdk_request` and `sdk_capabilities` (#3338)

`sdk_capabilities {device, bundle_id}` answers the capability document from the newest connection's
`hello` (or its latest `capabilities` message) and the ids in it. `sdk_request {device, bundle_id,
kind, payload?, timeout_ms?, process?}` checks, before any `req` is sent
(`sim_core::sdk_channel::capability`):

1. the kind and payload (`invalid_payload`, naming the field);
2. that the app declares the capability the kind needs (`capability_missing`, listing what it does
   declare): `trigger` needs `trigger`, `observation.*` `observation`, `webview.*` `webview`,
   `car.*` `car`, `accessibility.*` `accessibility`, `keystore.reset` `keystore`, an app-defined kind
   its own id. `capabilities` and `screen_identity` need none;
3. the deadline: `timeout_ms`, default 10 s, at most the channel's 30 s (`MAX_DEADLINE_MS`).

Then `max_requests` (`busy`) and the deadline (`timeout`; a late `res` is dropped) are the
connection's own. The request goes to the newest `welcome`d connection of the bundle, or the
`process` named, so an app that restarted answers from its new process. The error text starts with
its code. The channel is the one path: `backend: stock` answers `unsupported`. Preferences, SQL, the
keychain and network rules are not kinds: `prefs_*`, `db_*`, `reset_keychain` and `network_*` do them
from the host.

### Back pressure

- App to host: the SDK keeps its bounded buffer, its `BackPressureStrategy`, disk persistence and
  `RetryPolicy`. At most `window` batches are in flight unacked. A batch leaves the SDK's disk only
  on `accepted`; on `queue_full`, or a dropped connection, it stays on disk and is retried with
  backoff, under the same `id`. `urgent` batches go ahead of the queue.
- In simee: each (device, bundle) has an event log, a ring of 10,000 events or 16 MiB, whichever
  comes first, with a monotonic cursor. `sdk_events` long-polls it with the same cursor machinery as
  `watch`. A slow reader never holds an ack back: the ring drops the oldest events and tells the
  reader how many it missed (`dropped`). `queue_full` is only for a log that can't take a batch at
  all (one batch over the ring's size).
- Host to app: at most `max_requests` requests in flight per connection; the SDK answers more with
  `busy`. simee times a request out at `deadline_ms` (default 5 s, 30 s at most) and drops a late
  `res`.

### Several processes and several apps

Each app process opens its own connection; events carry the `process` from `hello`. Requests go to
the main process unless `sdk_request` names another. Two armed apps on one device share the listener
and are told apart by `bundle_id` and token (each app gets its own token).

### `sdk_events`, the log as a cursor feed

`sdk_events {device, bundle_id?, cursor?, kinds?, wait_ms?}` (#3337) long-polls the logs of the device's
host (`sim_api::sdk_host`): the events after `cursor`, oldest first, the next cursor, `dropped` and
`connected`. Without `bundle_id` it merges every bundle's log by arrival: each batch is stamped from
one counter per device when it is stored. The cursor is opaque: the host's generation (random per
host, so a restarted host refuses an older cursor and says to start again without one) and the ring
position of each bundle seen. A bundle the cursor hasn't seen reads from its oldest kept event. A page
holds at most 1000 events and the cursor says where the rest starts. `kinds` are `navigation`,
`interaction`, `handled_exception`, `crash`, `anr`, `hang`, `notification_action` and `custom` (any
other `type`); `Dropped` kinds never appear. A device with no host, or no app connected, waits out
`wait_ms` and answers no events with `connected: false`. `backend: stock` answers `unsupported`.
Until the endpoints (#2479, #2480) install a host per device (`SdkHost::install`), every device has none.
The MCP resource `simee://devices/{device}/sdk-events/{bundle_id}` reads the first page without a cursor.

### `sdk_add`, putting the SDK in a project (#3892)

`simee sdk add [path]` (the method `sdk_add {path?, platform?, module?, apply?, allow_dirty?}`) replaces the
manual steps: the dependency, a debug-only start and, for iOS, the `#if DEBUG` initialize call. The
detection and the plan are `sim_core::sdk_add`, over a project's files; `sim-api`'s `sdk_add.rs` reads the
directory and writes the plan. The names are the owner's (#3893): `dev.simee:simee-sdk`, package
`dev.simee.sdk` with entry point `Simee`, Swift package `simee-sdk`, module `SimeeSDK`. The versions and the
Swift package's URL are placeholders until #3203 and #3304 publish, so do not run `--apply` on a project you
keep until they do.

- **A dry run by default.** The answer is the unified diff of each file, the lines to add by hand where a piece
  can't be planned, and warnings (a `minSdk` below the SDK's). `--apply` writes it and never commits.
- **Dirty files are refused.** `git status` on each existing file the plan edits: a staged, unstaged or
  untracked change refuses the whole apply, names the file and writes nothing. `--allow-dirty` goes past it. A
  directory outside git is edited, since nothing says what is uncommitted.
- **Twice is once.** After an apply every piece is found, the answer is `already_added` and nothing is
  written, even though the files are now uncommitted.
- **Android.** The application module (several answer `choose`; pass `--module`), Kotlin or Groovy DSL, a
  `libs.versions.toml` entry and alias when the project has a catalog, a `debugImplementation` dependency and a
  `ContentProvider` initializer in the `debug` source set, so a release build holds no SDK code.
- **iOS.** `Package.swift` or XcodeGen's `project.yml`: the package, the target's product and the initialize
  call under `#if DEBUG`. An `.xcodeproj` answers `manual` with the steps: `project.pbxproj` is not edited yet
  (slice 4).
- **A shape it doesn't know** answers `manual` with the exact lines and where they go, never a guess.

Not here yet: `simee sdk remove` and `simee sdk doctor` (slice 2's rest), and the device checks that a debug build
reaches `sdk_events` and a release build has no SDK classes, which wait for #3203 and #3304.

## Ownership

| Part | Owner |
| --- | --- |
| The channel's wire types | `sim-core` (a `sdk_channel` module, #2479), with golden JSON lines in `crates/sim-core/testdata/sdk/` that the Kotlin and Swift tests read, so the three implementations can't drift |
| The connection protocol and event log | `sim-core` (`sdk_channel::conn`, a state machine with `now` passed in, and `sdk_channel::ring`, #3323); the socket thread is `sim-api`'s `sdk_host.rs` |
| The event JSON inside `batch` | AutoMobile's `protocol/SdkEvent.kt` and `Events/SdkEvent.swift`, unchanged; `sim-core` decodes them and keeps unknown types raw |
| `ios/sdk-wire` | stays AutoMobile's. Its in-app-only models (capabilities, observation, WebView, CarPlay, triggers) move into `ondevice/ios` with the iOS SDK's port; `SdkRoute` and `SdkSimulatorPort` don't, since the new SDK serves no routes |
| `ios/sdk-port-contract.json` | stays AutoMobile's, for its runner-era SDK server; simee's channel doesn't read it |
| The Android SDK's broadcast receivers | the inbound ones (network mock rules, error simulation, biometric override, recomposition and frame-metrics control, notification post) control host-possible features and aren't ported. CtrlProxy's `SdkBatchReceivers.kt` stays in `ondevice/android/control-proxy` for apps with an older SDK, used only by AutoMobile's own CtrlProxy path; simee doesn't read it |

## Changes to the child issues

- **#2479 (Android).** Native is emu's NAT redirect of `10.0.2.2:41000` to `<avd>/simee/sdk.sock`;
  stock is an `adb reverse` port the SDK dials. CtrlProxy's relay is not a path, so #2479 no longer
  needs #2457. It also writes and removes the channel file, and adds `sim_core::sdk_channel` with the
  golden lines.
- **#2480 (iOS).** simee listens on an ephemeral loopback port named in the channel file, not on
  `sdk-port-contract.json`'s ports; physical devices are a follow-up.
- **#2481 (`sdk_events`).** The kinds are navigation, interaction, handled exception, crash, ANR
  and hang, notification action and custom events. Network, WebSocket frame, log, broadcast, frame
  metrics, storage changed and lifecycle events are dropped: `network_flows`, `logs`, `frames`,
  `prefs`, `db` and `app_state` read those from the host.
- **#2482 (`sdk_request`).** Add `car.templates`, `car.action`, `accessibility.focus` and
  `accessibility.magic_tap` to its kinds; `keystore.reset` comes with #2517.
- **To file:** the port of the in-app-only SDK modules into `ondevice/android` and `ondevice/ios`, including the
  socket client this design describes.

## Open questions, for the issues that build it

- emu's NAT redirect is built (#3431): `emu-vmm`'s `net::Config::sdk_socket`, set by `apps/emu` to
  `<avd>/simee/sdk.sock`, sends the guest's connections to `10.0.2.2:41000` there (RST when nothing
  listens; unsupported on Windows). The AVD check with the Playground fixture stays in #2479.
- Whether an Android app without the `INTERNET` permission can connect to `127.0.0.1` over the
  reverse port is untested. The SDK's manifest declares only `ACCESS_NETWORK_STATE`, so the port
  may have to add `INTERNET` to its debug manifest.
- The 10,000-event and 16 MiB ring sizes are a starting point, not measured; #2481 measures memory
  per device with a busy app before fixing them.
