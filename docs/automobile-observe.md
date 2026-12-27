# AutoMobile on simee's observe and watch

What AutoMobile can take from simee instead of installing its CtrlProxy apps, what still needs an app,
and how simee's observe frames map onto AutoMobile's node fields (#2123, part of #2112). The wire
format itself is [docs/observe.md](observe.md); the methods are in [docs/api.md](api.md).

AutoMobile is read at commit `10138d1c` of `auto-mobile-oss/auto-mobile` (the project moved from
`kaeawc/auto-mobile`). Its paths below are relative to that repository's root, with line numbers at
that commit.

Status words used on this page:

- **today**: a simee method on main does it now (it is in `crates/sim-api/src/methods.rs` and
  `docs/api.md`).
- **planned**: an open simee issue does it; the issue is named.
- **app only**: it needs code in an Android app or an iOS test runner, for the reason given.

## CtrlProxy parity on Android

AutoMobile's Android CtrlProxy is an accessibility service, an input method and a device admin in one
APK (`android/control-proxy/src/main/kotlin/dev/jasonpearson/automobile/ctrlproxy/`). Its requests
are dispatched in `CtrlProxyMessageHandler.kt` by group: hierarchy, text, node, device, prototype,
storage, system and gesture. This table takes them in that order.

| CtrlProxy capability | simee | Status |
| --- | --- | --- |
| Hierarchy (`request_hierarchy`) | `observe`: every window, focus and the display, from the `app_process` UiAutomation reader | today (#2121, reader #2104) |
| Freshness (`request_hierarchy_if_stale`, `set_hierarchy_interval`, `hierarchy_update` pushes) | `watch`: a long poll on a cursor that answers debounced diffs | today (#2121) |
| Hit test (`request_hit_test`) | `a11y_element` answers from a `uiautomator` dump; on an observe frame the client walks the bounds itself | today (`a11y_element`; on an observe frame the client walks the bounds) |
| Current focus and traversal order (`get_current_focus`, `get_traversal_order`) | the frame's `focus` and each node's `order` | today (#2121) |
| Accessibility audit | `contrast_check` judges contrast from pixels; `a11y_audit` is the node-level audit | today (`contrast_check`; `a11y_audit` runs WCAG rules over the tree) |
| Screenshots (`request_screenshot`) | `screenshot`: emu's framebuffer, read on the host, no call into the device | today |
| Gestures (tap, swipe, two-finger swipe, drag, pinch, gesture start/move/end) | `tap`, `swipe`, `scroll`, `pinch`, `multi_touch`, `drag_path`, `drag_and_drop`, and `touch` for one raw sample at a time | today |
| Node actions (`request_action`: click, long click, scroll, focus, set text, copy, paste, ...) | `act {device, window, key, action, args}` | today (#2115) |
| Global actions (`request_global_action`: back, home, recents, notifications) | `global_action`; `button` already presses back and home as keys | today (#2429, #2115) |
| Text entry (`request_set_text`, `request_insert_text`) | `type` (keys or paste), `key`, `select`; `act` with `set_text` | today (`type`; `act` with `set_text`, #2115) |
| Clipboard (`request_clipboard`) | `clipboard_get`, `clipboard_set`: emu's clipboard pipe | today |
| Rotate, shake, location, fingerprint | `rotate`, `shake`, `location` and `location_route`, `biometric`: emu's console (`console` sends any other console command) | today |
| Settings (`request_settings_get`, `put`, `list`) | `exec` running `settings`; `accessibility`, `locale`, `display_density` and `appearance` for the common ones | today (no dedicated settings method) |
| Permissions (`get_permission`) | `privacy` grants, revokes, denies, resets and reads (`action: read`, #2470) | today |
| Launch, packages (`request_launch_intent`, `request_installed_packages`, `request_package_info`) | `launch`, `terminate`, `apps`, `install`, `uninstall` | today |
| Device info (`request_device_info`) | `info`, `screen`, `devices` | today |
| Preferences and DataStore (`get_preferences`, `set_preference`, `get_data_store`, ...) | `prefs_stores`, `prefs_read`, `prefs_write`, `prefs_delete`, `prefs_batch` (SharedPreferences and DataStore) | today |
| Storage subscriptions (`subscribe_storage`) | `prefs_watch` (#179) | today |
| CA certificates (`install_ca_cert`, `remove_ca_cert`) | `cert_install`, `cert_remove`, `certs`; `network_inspect` installs simee's own CA | today (system scope needs a google_apis image) |
| Network mocks and errors (`set_network_mock_rules`, `set_network_error_simulation`) | `network_mock` (responses and delays), `network_shape` (loss, latency, offline) | today |
| Screen recording (`start_recording`, `stop_recording`) | `record_start`, `record_stop` | today |
| Guest audio capture | `audio_capture_start`, `audio_capture_stop`: emu's playback tap | today |
| Logcat, frame metrics, recompositions | `logs`; `frame_stats` and the perf store (`perf_series`); `ui_updates` (`set_recomposition_tracking`) | today |

## What still needs an app

These need code running as an app in the device. simee doesn't plan to replace them in #2112; each has
a direction for later.

- **The custom input method** (`ime/CtrlProxyIme.kt`). It commits text grapheme by grapheme through the
  input connection and switches keyboard profiles, so an app sees exactly the text and the IME actions
  a soft keyboard would send. simee's `type` presses keys or pastes, and `act` with `set_text` replaces
  a field's text through accessibility: neither goes through an input method. Direction: keep the IME
  as an optional install for tests that need input-method semantics, and use `type` and `act`
  everywhere else.
- **On-device overlays and prototype windows** (`OverlayManager.kt`, `HighlightOverlayView.kt`,
  `prototype/`). Highlights and prototypes are windows the app draws in the device. Direction:
  draw highlights on the host, over the screenshots and frames simee already reads from the
  framebuffer, which leaves the device's windows and the observe tree unchanged. Prototype windows
  stay in the app.
  Status (#2525): `highlight` keeps the shapes per device (`<state dir>/highlight/`); `sim_core::highlight`
  rasterizes them and `highlight_store::Watcher` reads them per frame (one `stat` per 50 ms, a parse
  only when the file changed, the ttl honored). Drawn today: `screenshot {highlights: true}` (both
  platforms, before the image is scaled) and streams on Linux (`sim-encode`'s `HighlightSource`, on a
  copy of each frame, shapes scaled from device pixels) and the desktop's main window, over the screen.
  Still to come: macOS streams and recordings, whose pictures are IOSurfaces (a copy into a pool, with
  the drawing on it).
- **The device admin** (`AutoMobileDeviceAdminReceiver.kt`). CtrlProxy uses it for one thing: installing
  CA certificates through `DevicePolicyManager.installCaCert` (`CtrlProxy.kt:663-675`). simee's
  `cert_install` writes the system store as root instead, so on simee devices the admin isn't needed
  for certificates. Two related features don't use the admin: keystore reset goes through a content
  provider the app under test ships (`<package>.automobile.keystore`, `storage/KeystoreReset.kt`), and
  attestation generates a key in CtrlProxy's own keystore (`storage/KeystoreAttestation.kt`). simee's
  `keystore` (#2517) resets with no provider (`keystore_cli_v2` as the app's uid) and asks CtrlProxy
  for the attestation; whether the shell-uid reader could attest a key has not been tried.
- **The AutoMobile SDK's broadcast channel.** The SDK in the app under test sends event batches and ANRs
  as broadcasts to CtrlProxy (`dev.jasonpearson.automobile.sdk.EVENT_BATCH`, `...sdk.ANR`;
  `SdkBatchReceivers.kt`). With no CtrlProxy installed, nothing receives them. Direction: move the
  channel to a socket that simee's reader or simee itself listens on, so the SDK sends to it and
  AutoMobile reads it through simee. The design is [design/sdk-channel.md](design/sdk-channel.md) (#2478).

## iOS

AutoMobile's iOS observation comes from an XCUITest runner (`ios/control-proxy/`), which
`IOSCtrlProxyClient` (`src/features/observe/ios/IOSCtrlProxyClient.ts:125`) talks to. The runner
walks XCUITest snapshots and finds changes by polling: every 1000 ms
(`ios/control-proxy/Sources/CtrlProxy/HierarchyDebouncer.swift:8`), backing off up to four times that
on a static screen (lines 20-24).

**What replaces its observation.** The in-device accessibility helper (`axserver`, #2118), spawned
into the device by simee, reads each app's tree with one `XCTAutomationSupport` call and answers
`observe` and `watch` in the same format as Android (`source: "axserver"`). The spikes in
[docs/research/a11y-tree.md "In-device helper spikes"](research/a11y-tree.md#in-device-helper-spikes-2117)
found:

- S1: the one-call read works on iOS 26.5 and 27.2 for SpringBoard, its alerts, the keyboard (in the
  app's own tree) and Safari's page (one more call per remote element). The target process needs
  application accessibility turned on first, and the helper has to find the frontmost pids itself.
- S2: accessibility notifications reach a helper's observer: screen and layout changes, value changes,
  app switches (1021) and input completed (4002) are the useful triggers. Scrolling a web page gives
  only 4002 and a very noisy 1025, so watch also reads after simee's own input (#2119).
- S3: an element's accessibility identity isn't stable across rebuilds, so iOS keys are structural
  (path with role and identifier), with the identity kept only as a matching hint.
- S4: automation mode adds container nodes and is reset when an observer process exits, including
  under other clients; asserting and restoring it is #2120. The helper coexisted with Maestro's XCTest
  driver; AutoMobile's runner was not tried.
- S5: there is no host-only push, so the helper runs in the device.

SpringBoard arrives through `watch` like any other window, so AutoMobile no longer needs to treat a
cached SpringBoard capture as always stale.

**Automation mode (#2228).** AutoMobile passes nothing: on iOS, `observe` and `watch` turn the
device's automation mode on, since without it the helper reads no windows. The setting is
device-wide, so XCUITest and other accessibility clients see it while the reader runs. simee puts
it back as it was when the reader stops: at `observe_stop`, at the end of a one-shot CLI call, or
when the serving process shuts down. Each frame's `automation` says whether it was on. Passing
`automation: "off"` keeps simee from setting it, and then the frames may hold no windows. See
[observe.md "Automation mode"](observe.md#automation-mode-ios).

**What the runner keeps.** The runner stays for what simee doesn't do yet:

- requests that go through XCUITest or the app's process: `request_sdk_*` (the iOS SDK channel),
  `request_storekit`, `request_siri`, `get_voiceover_state` and `set_voiceover_state`,
  `request_accessibility_focus`, `request_magic_tap`, `request_accessibility_audit` (XCUITest's audit),
  `query_core_data`;
- node actions (`request_action`), until #2115 decides what `act` does on iOS (`docs/observe.md` says it
  is not decided);
- any input simee's HID path doesn't cover for a given test. simee's `tap`, `swipe`, `pinch`,
  `multi_touch`, `drag_path`, `type`, `key` and `button` drive iOS devices today without the runner.

Preferences, databases, clipboard, location, rotation, permissions, launch, network mocks and screenshots
already have simee methods on iOS (`prefs_*`, `db_*`, `clipboard_*`, `location`, `rotate`, `privacy`,
`launch`, `network_mock`, `screenshot`).

## Field mapping

On iOS `view: automobile` does this conversion (#5457): each node of its frame has AutoMobile's attributes in `$`
and, when there are any, `extras`, so AutoMobile's node is `{$, extras, node}` with `node` the converted `children`
([observe.md](observe.md#automobiles-view-ios)). On Android the view prunes as AutoMobile does and the table below maps the fields.

A converter from an observe frame to AutoMobile's `ViewHierarchyResult` fills one AutoMobile node per
observe node, children under `node`. AutoMobile's node type is `ViewHierarchyNode`
(`src/models/ViewHierarchyResult.ts:313`); iOS nodes keep their attributes under `$`
(`src/features/observe/ios/IosHierarchyConverter.ts:11-16`), Android nodes are flat. The runner-side
types are `UIElementInfo` on iOS (`ios/control-proxy/Sources/CtrlProxy/Models/UIElementInfo.swift:3-46`)
and on Android (`android/control-proxy/src/main/kotlin/dev/jasonpearson/automobile/ctrlproxy/models/UIElementInfo.kt:29-77`).

### Points and pixels

simee's bounds are always integer pixels of the window's display, `{x, y, width, height}`, and each
display carries `scale`, pixels per point (`docs/observe.md` "Bounds and scale"). AutoMobile's
`ElementBounds` is `{left, top, right, bottom}` (`src/models/ElementBounds.ts:4-9`) in a different unit
per platform (`src/models/ViewHierarchyResult.ts:319-323`):

- **Android: pixels.** CtrlProxy copies `getBoundsInScreen`'s `Rect` as is
  (`ctrlproxy/ViewHierarchyExtractor.kt:1533-1534`, `ctrlproxy/models/ElementBounds.kt:12-13`), and the
  hierarchy's `nativeScale` is exactly 1 (`src/models/ViewHierarchyResult.ts:143-148`). Convert with
  `left = x`, `top = y`, `right = x + width`, `bottom = y + height`. No division.
- **iOS: points.** The runner builds bounds from the XCUITest frame in points with
  `ElementBounds(clamping:)`, which truncates each edge toward zero to an `Int`
  (`ios/control-proxy/Sources/CtrlProxy/Models/ElementBounds.swift:19-35`, called at
  `ElementLocator+Snapshot.swift:391`). The hierarchy also carries `nativeScale`, `UIScreen.nativeScale`
  (`src/features/observe/ios/types.ts:121-124`), which AutoMobile uses to go from points to screenshot
  pixels (`src/features/observe/hierarchyScreenSize.ts:24-29`). simee's iOS `scale` is that same
  `nativeScale`. Convert with `left = x / scale`, `top = y / scale`, `right = (x + width) / scale`,
  `bottom = (y + height) / scale`, keeping the fraction; set the result's `nativeScale` and
  `screenScale` from the display's `scale`.

Two differences from the runner on iOS follow. simee rounds each edge to the nearest pixel, so dividing
gives the point edge within half a pixel; the runner truncates to whole points, so its edges can be up
to one point lower. And AutoMobile's TypeScript type already treats bounds as plain numbers (the comment
at `ViewHierarchyResult.ts:319-323`), so fractional points need no change on that side. A converter that
must match the runner exactly can truncate each converted edge, as `view: automobile` does in `$` (the node's own
`bounds` stay pixels).

To tap a node from an observe frame, use its pixels directly: simee's `tap` takes the same pixels.

### Node fields

| AutoMobile field | Android, from the observe node | iOS, from the observe node |
| --- | --- | --- |
| `text` | `native.text`, which the reader and the stock path (#4467) already mask as one `•` per UTF-16 unit when `native.flags` holds `password` (CtrlProxy masks, `ViewHierarchyExtractor.kt:1656-1658`) | `label` (the runner puts the label in `text` for every element, text fields included: `ElementLocator+Snapshot.swift:508`, 520-521) |
| `value` | not set by CtrlProxy | `value` for a text field, kept as read (whitespace too); `""` for an empty one, including one whose value is its placeholder (iOS 27.2 reads an empty field's placeholder out as its value; an unreadable one is null); a secure field's is one `•` per grapheme, null when empty. **A field whose typed text equals its placeholder also reads `""`**: the helper's data (`value`, `placeholder`, `traits`) is the same for it as for an empty field, so the read can't tell them apart and takes the empty one (no capture has such a field; a simulator may show a trait that differs). AutoMobile's observe keeps the raw value (`ElementLocator+Snapshot.swift:558-575`); its text edits read the field as empty when value equals placeholder (`GesturePerformer+DestructiveKeyPolicy.swift:73-75`, `GesturePerformer+TextInput.swift:27-28`), the same ambiguity |
| `content-desc` | `native.desc` | not set (the runner never sets it) |
| `resource-id` | `native.resource-id` (or `identifier`) | `identifier` |
| `class` | `native.class`, left out when it is `android.view.View`, `android.widget.FrameLayout`, `android.widget.ScrollView` or `android.widget.TextView` (`ViewHierarchyExtractor.kt:282-288`, 1647-1652) | a UIKit class name derived from the element type (`UIButton`, `UILabel`, `UITextField`; `ElementLocator+Optimization.swift:30-62`); the element type is `native.automation_type`, and any type AutoMobile has no name for is `UIView` |
| `role` | left out (CtrlProxy's extractor doesn't set it) | AutoMobile's role names, not simee's: `textfield` for `text_field`, `listitem` for `list_item`, `text`, `button`, `image`, `link`, `switch`, `checkbox`, `radio`, `slider`, `list`, `tab` (`ElementLocator+Optimization.swift:69-89`); `heading` when `heading` is true (AutoMobile knows the header trait only of an app with its SDK, `extras["sdk.accessibilityTraits"]`; without it such a label is `text`) |
| `hint-text` | `hint` | `hint` (the placeholder, also kept in `native.placeholder`) |
| `bounds` | see above, pixels | see above, points; left out when the box has no area |
| `clickable` | `"true"` when `native.flags` holds `clickable` | `"true"` for an enabled control (the runner's list is `isActuallyClickableType`, `ElementLocator+Optimization.swift:114`) |
| `enabled` | `"false"` only when `enabled` is false; otherwise left out | left out |
| `focusable` | `"true"` when true | left out |
| `focused` | `"true"` when true | `"true"` when true |
| `accessibility-focused` | `"true"` when `native.flags` holds `accessibility_focused` | left out |
| `scrollable` | `"true"` when `native.flags` holds `scrollable` | `"true"` for `scroll_view`, `list`, `web` and a text view |
| `password` | `"true"` when `native.flags` holds `password` | `"true"` when `native.flags` holds `password` (set for a secure text field, `native.automation_type` 50, and for a web `<input type=password>`, automation type 0 with the private trait bit `1 << 24` in `native.traits`) |
| `checkable` | `"true"` when `native.flags` holds `checkable` | `"true"` for `switch`, `checkbox` and `radio` |
| `checked` | `"true"` or `"false"` when checkable | `"true"` when `checked` is true |
| `selected` | `"true"` when true | `"true"` when true |
| `long-clickable` | `"true"` when `native.flags` holds `long_clickable` | left out |
| `heading` | `"true"` when `heading` is true | through `role` |
| `test-tag`, `container-title` | `native.test-tag`, `native.container-title` (#4466) | left out |
| `pane-title`, `state-description`, `error-message`, `tooltip-text` | `native.pane_title`, `native.state_description`, `native.error`, `native.tooltip` | left out |
| `unique-id`, `visible-to-user` | `native.unique_id`; `true` when `native.flags` holds `visible_to_user` | left out |
| `collection-row-index`, `collection-column-index` | `native.collection_item.row`, `.column` | left out |
| `actions` | `actions` without the `custom:` ones (CtrlProxy keeps only the standard actions, `ViewHierarchyExtractor.kt:1685-1691`) | `["set_text", "clear_text"]` for an enabled text field, else left out |
| `semantic-links` | not mapped | a link's own label, `[{text, occurrence: 0}]` (`ElementLocator+Snapshot.swift`) |
| `view-id` | `native.resource-id`, else a stable id derived from the node's `key` | `identifier`, else AutoMobile's id of the node's content, `s2-<hash>` (`StableNodeIdentity.ts`): the same id AutoMobile gives while the tree under the node is the same |
| `node` | `children`, converted the same way | `children`, under `$`'s sibling `node` |

The booleans are strings, and false is mostly "left out", not `"false"`: both runners write only
`"true"` except for Android's `enabled` and `checked` (`ViewHierarchyExtractor.kt:1743-1752`;
`ElementLocator+Snapshot.swift:520-547`). Code that compares with `"false"` would see a different tree.

What AutoMobile's iOS tree can have and `view: automobile` leaves out, as AutoMobile does when it is absent:

- `content-desc`, `test-tag`, `enabled`, `focusable`, `accessibility-focused`, `long-clickable`, `state-description`
  and `error-message`: its runner never sets them on iOS.
- `space` (a visionOS ornament): the helper doesn't say which window is one.
- `extras` from an app's AutoMobile SDK (`sdk.*`: colors, fonts, traits, nodes only the SDK sees): simee reads no
  app's view hierarchy. The one extra it gives is `automobile:iosWindowLayer`.
- The windows of the other apps on an iPad screen, which AutoMobile adds with `automobile:iosWindowPackage`: the view
  is of the app in front. `view: raw` has them all.
- `fallbackToSpringboard`, `systemInsets` and `insets`: the first is the runner's own diagnosis, the others are the
  display's `safe_area` in pixels.

### Window fields

`ViewHierarchyWindowInfo` (`src/models/ViewHierarchyResult.ts:262-270`) takes:

| AutoMobile | From the observe window |
| --- | --- |
| `id` | `id` |
| `displayId` | `display` |
| `isActive`, `isFocused` | `active`, `focused` |
| `bounds` | `bounds`, converted as above |
| `windowLayer` | `layer` |
| `packageName` | `app` |
| `type` | Android's `AccessibilityWindowInfo` type number from `kind`: `app` 1, `keyboard` 2, `system` 3, `overlay` 4 |

`kind` folds `TYPE_SPLIT_SCREEN_DIVIDER` (5) into `system` and `TYPE_MAGNIFICATION_OVERLAY` (6) into
`overlay`, so those two numbers can't be recovered; nothing in AutoMobile's window filtering was found to
need them.

The hierarchy-level fields come from the envelope: `packageName` from `primary_window.app` on Android
(AutoMobile's primary window, not the focused window's `app`, which is the keyboard's while it has focus: #4469),
`foregroundActivity` from `foreground_activity`, `accessibility-focused-element` from `a11y_focus`,
`contentHiddenRegions` from `hidden_regions` (`area_percent` is its `areaPercent`),
`ctrlProxyIncompleteReason` from the view's `incomplete` and `sources` from `sources` (`docs/observe.md` "AutoMobile's view"), the
focused window's `app` on iOS,
`rotation` from the window's display, `updatedAt` from `device_uptime_ms` (it is a device clock, as
AutoMobile's own `updatedAt` is), and the screen size from the display's `width` and `height` (divided
by `scale` on iOS).

### What doesn't carry over

- Keys: simee's `key` is the node's identity across reads (`docs/observe.md` "Keys"). AutoMobile derives
  `view-id` from the resource id or a path hash. The converter can keep both: `view-id` as AutoMobile
  computes it, `key` in `extras` for diff matching. A node of the iOS view has both: `$`'s `view-id` and its own `key`.
- Hashes: AutoMobile's iOS hasher is seeded per process and skips bounds; simee's window hash is fixed
  and covers bounds, so AutoMobile should compare simee's hashes, not recompute its own.
- Filtering: CtrlProxy drops off-screen nodes and collapses some wrappers before sending; simee sends
  the tree as read, unless the call asks `view: automobile` on Android (#4462), which applies the same
  extractor rules, occlusion (with `occlusionState`, `occludedBy` and `occludedByViewId` as `native.occlusion_state`,
  `native.occluded_by` and `native.occluded_by_key`) and window order, keeping simee's keys, or on iOS (#5457), which
  applies the runner's and the converter's (`filterHierarchyNode` in `IosHierarchyConverter.ts`). Without a view,
  AutoMobile's existing filters apply after conversion.
- Depth: AutoMobile's runner reads 30 levels of an iOS tree and says `max_depth` past them; simee's view has every level the helper read.
- Android `input-type` is a name in CtrlProxy (`NodeFieldNames.kt:40-57`) and the number in simee's
  `native.input_type`.

## AutoMobile-side changes

**To file in AutoMobile's repository after simee's #2121 merges (owner decision, 2026-12-06), not
before.** Each is ready to paste.

1. **Add a simee observation adapter beside the CtrlProxy clients.**
   On a simee device, hold one connection to simee's API and answer observation from it, next to
   `IOSCtrlProxyClient` and `AndroidCtrlProxyClient`. Pick it when simee manages the device; keep CtrlProxy
   for every other device.
2. **Convert simee observe frames to `ViewHierarchyResult`.**
   On iOS, read `view: automobile`, whose nodes have the attributes in `$`. On Android, implement the mapping in
   simee's `docs/automobile-observe.md` (string booleans, `resource-id`, class names). Test it against simee's fixtures in
   `crates/sim-core/testdata/observe/`, copied into AutoMobile's tests.
3. **Use `observe` instead of `request_hierarchy` on simee devices.**
   The adapter's hierarchy read calls simee's `observe`. `request_hierarchy_if_stale` becomes a read of
   the frame the adapter already holds from `watch`.
4. **Use `watch` instead of `hierarchy_update` and the 1 s poll.**
   Long-poll simee's `watch` with a cursor and apply its diffs; on a refused diff or `reset`, start
   again with `watch` without a cursor. This replaces the runner's polling debouncer on iOS and the
   `hierarchy_update` pushes on both platforms.
5. **Drop the SpringBoard cache exception and the forced direct check on simee devices.**
   `CtrlProxyHierarchy.ts` never serves a cached SpringBoard capture and forces a capture for it
   (lines 380, 404, 480, 692-706). Frames from simee's `watch` include SpringBoard's windows, so the
   cache can serve them like any other.
6. **Use simee's node and global actions on Android.**
   Once simee's `act` and `global_action` (#2115) land, route `request_action` and `request_global_action`
   to them on simee devices, keyed by the observe node's `key`.
7. **Design a socket channel for the AutoMobile SDK.**
   Replace the SDK's broadcasts to CtrlProxy (`EVENT_BATCH`, `ANR`) with a socket that works without
   CtrlProxy installed; simee's side is [design/sdk-channel.md](design/sdk-channel.md) (#2478).

The fixtures named in item 2 live in `crates/sim-core/testdata/observe/`, and the sim-core test
`a11y/automobile_fixture_tests.rs` parses each with the v1 types and checks its hashes:

- `android-settings-api36.json` is `simee observe` on an API 36 AVD showing Settings, cut to the search bar
  and two rows; the test checks the Android mapping above (text, resource id, class, pixel bounds, string
  booleans).
- `ios-settings-26.5.json` is `simee observe --automation assert` on an iPhone 17 (iOS 26.5, scale 3) showing
  Settings, cut to the title, two rows and the search field; the test checks the iOS mapping above (label as
  `text`, class and role from simee's role, bounds in whole-or-fractional points through `scale`, string
  booleans, `value` on the text field).
- `ios-settings-26.5-search.json` and `ios-settings-26.5-search.diff.json` are the frame after a tap on the
  search field and the diff to it: the keyboard window is added, the app window changes and the field takes
  focus. `simee watch --automation assert` produced the real pair; the fixtures are cut like the others, and
  the trimmed diff is `Frame::diff` of the two trimmed frames, because the real diff's window hashes cover
  the whole untrimmed window. The test applies it to the first frame, checks the hashes after it, and checks
  the result equals the second frame.

Each fixture has its ids and order renumbered, its window hash recomputed, the device blanked and no user
data. AutoMobile's tests copy the directory.
