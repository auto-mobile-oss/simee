# Prototype specs (`simee-prototype`)

`crates/sim-prototype` is a pure-Rust port of AutoMobile's prototype spec host logic
(`src/features/prototype/*`), so simee can validate, patch and track a spec without a Node
process. It has no device code and no FFI; it is below `sim-api` and has no API method yet (#2526,
part of #2427).

| Piece | Module | What it does |
| --- | --- | --- |
| Validator | `validate`, `semantic`, `policy`, `platform`, `state_types`, `check_pattern`, `contract`, `budget` | Walks the shared contract (`contract/prototype-spec-contract.json`) and reports the first error with a JSON path, in the order every host reports it. |
| Limits | `contract`, `validate` | 1 MiB, 2000 nodes per rendered screen (10000 per spec), depth 24, and the rest of the contract's `limits`; `large_budget` selects the budget a runtime advertising `prototype_large_budget_v1` raises. |
| Capability gates | `capability` | A gate names a capability and finds the fields that need it. `ValidationOptions::supported_capabilities` refuses a spec the renderer cannot draw: `$`: `Unsupported capabilities: a, b`. |
| Patches | `patch` | `add`, `replace`, `remove`, `test` on `/data` and `/state`, and `replaceNode`. Pure and atomic; at most 64 ops; the first error in op order wins. |
| Revisions | `revisions` | The specs the host saw land, per id: the first show is 1, each show or landed patch adds one, 20 kept per id, 32 MiB overall, session filters. |
| Conflicts | `conflict` | A host `/data` patch after a device data write needs a `baseRevision`, and conflicts when a newer write touched an overlapping path (`DataPatchGuard`); `parse_patch_reply` keeps the well-formed fields of a device's answer. |
| Events | `events` | One bounded buffer (64) per session, device and prototype; the high-water sequence drops duplicates and late arrivals; delivery is destructive and filtered. |

## Input and errors

`validate_spec` takes JSON text and decodes it strictly: no duplicate member names, no lone
surrogate escapes, no number outside the finite range, nesting of at most 128, one leading
byte-order mark. `validate_spec_bytes` refuses invalid UTF-8 rather than repairing it.
`validate_value` takes a decoded value and measures its compact JSON. All three answer
`Result<(), ValidationError>` with `path` and `message`; `$` is the document, other paths are
`root.children[1].text` or `root["a-b"]`.

A patch addresses `/data/<pointer>`, `/state/<key>` or a node by id (`replaceNode`), never
`/root`, `/window` or `/theme`. `apply_patch` returns the patched spec; validate it with
`validate_value` before showing it. A spec patched on `/state` needs a `baseRevision`
(`patch_touches_state`); `patch_data_paths` lists the paths for `data_patch_guard`.

## The corpus

`crates/sim-prototype/testdata/prototype-spec/` is AutoMobile's shared corpus, copied unchanged
at commit `c3d9a7e29f26e7e1395431c38a91af09bd82b7b8` (`NOTICE.md` has the license): 496 valid
specs, 2189 invalid ones with the path (and for some, the message) each must be rejected at, 118
patch cases and the revision case. AutoMobile's TypeScript, Kotlin and Swift validators all run
it; this crate runs it in `tests/corpus.rs` and `tests/patch.rs`.

| Corpus | Result |
| --- | --- |
| `valid/` (496) | all accepted |
| `patch/` (118) | all behave as recorded, including the seven whose patched spec must fail validation |
| `invalid/` (2189) | 2000 rejected at the recorded path, with the recorded message where every host compares it |
| capability sets of the valid specs | the gate table names exactly the recorded set for all 496 |

No invalid spec is rejected at a different path than the corpus names: the other 189 are specs
this crate accepts because the check that rejects them is not ported yet.
`testdata/corpus-baseline.txt` lists them. It only shrinks: `tests/corpus.rs` fails on a new
mismatch and on a fixture that now matches but is still listed
(`PROTOTYPE_CORPUS_REPORT=1 cargo test -p simee-prototype --test corpus` rewrites it).

## The `map` node on Android

iOS draws a `map` node with MapKit. On Android ProtoViewer draws it with MapLibre Native (#4098),
in its own Gradle module, `ondevice/android/prototype-map-maplibre`, on the owner's conditions of
2026-12-20: an optional module for ProtoViewer and apps stamped from it, never in CtrlProxy; a plain
offline style; no bundled tile source or key; the APK size measured before the dependency merged.

- **Who links it.** `protoviewer` does. `control-proxy` never does: `verifyCtrlProxyHasNoMapRenderer`
  resolves its runtime classpath and fails on `org.maplibre.*` or the module, and
  `PrototypeRuntimeIsolationTest` fails if MapLibre loads on its classpath or it registers `map` or
  advertises a `prototype_platform_map*` capability. The app shell template does not link it yet (#4684).
- **What it advertises.** A host that registers `PrototypeMapModule(MapLibrePrototypeEngine())`
  advertises `prototype_platform_map_v1` and `prototype_platform_map_maplibre_v1` (a module's
  `additionalCapabilities`, so only a host that registers the module advertises them). ProtoViewer
  does. A host without the module refuses a spec with a `map` node as before:
  `Unsupported capabilities: prototype_platform_map_v1`, and a `backend: "google"` map stays refused
  (`prototype_platform_map_google_v1`) everywhere.
- **What draws what.** MapLibre draws the base map, the camera and the polylines. Compose draws each
  marker over it at the point MapLibre projects its coordinate to, so a marker is a real
  accessibility node: its title is its label, its role is button, and its test tag is
  `<node id>/marker/<marker id>`, as on iOS. A marker with `icon.asset` draws that asset, a marker with
  an icon name draws that Material icon, and one with neither draws a pin; `heading` rotates the
  icon and `animateMs` glides a moved marker.
- **Camera and fit.** The camera is the authored `camera` or the object `/data` holds at
  `camera.data`. `fit: markers` or `route` frames those points with 32 dp of padding, at least
  0.002 degrees across so one marker does not zoom to the pole, after the camera, so the fit wins as on
  iOS. The contract's zoom counts 256-point tiles and MapLibre's 512-point ones, so MapLibre gets
  `zoom - 1`.
- **A marker tap.** It runs the node's `onMarkerTap`, bound to the marker's data row, and every
  `emit` it runs, nested ones in `onSuccess`, `onError` and timers included, carries
  `markerId` in its context beside the authored entries (`PrototypeMapTap.stamp`). A simulated
  `map.markerTap {markerId}` runs the spec's `platform.on["map.markerTap"]` handlers through the same
  stamp, so the field is filled the same way; `markerId` must be a non-blank string of at most 256
  characters, else the simulation is refused.
- **No network.** The style (`PlainMapStyle`) is a flat background with no source, sprite or glyph
  URL. `mapStyle: "streets"` draws the same plain style with the "Offline map" chip iOS shows without
  network consent, because the contract names no tile source and none is bundled. Two locks sit
  behind that: MapLibre is told it is offline (`MapLibre.setConnected(false)`), and its HTTP client is
  replaced by one that fails every request before a connection opens (`BlockedMapNetwork`).
- **Lifecycle.** One native map per `map` node, built when the node enters the composition and
  released when it leaves it (a screen change, the module closing, the activity going away on
  rotation, which composes a fresh one). `PrototypeMapLifecycle` forwards the host's lifecycle to the
  `MapView` in order and ends it once: pause, stop, destroy, and nothing after.
- **License.** MapLibre Native is BSD-2-Clause. ProtoViewer's strict license check allows it
  (`license-config/licenses/BSD-2-Clause.json`), its notices screen lists it, and `ondevice/NOTICE`
  names it. Its manifest permissions for location and Wi-Fi state are removed from the merged
  manifest; the module needs neither.

| Measured, `:protoviewer:assembleRelease` (R8 on, debug-signed), one ABI per build | Without | With | Grows by |
| --- | --- | --- | --- |
| arm64-v8a | 6,851,019 B (6.53 MiB) | 20,229,804 B (19.29 MiB) | +13,378,785 B (+12.76 MiB) |
| armeabi-v7a | 6,848,293 B (6.53 MiB) | 16,804,184 B (16.03 MiB) | +9,955,891 B (+9.49 MiB) |
| x86 | 6,849,373 B (6.53 MiB) | 20,593,936 B (19.64 MiB) | +13,744,563 B (+13.11 MiB) |
| x86_64 | 6,851,168 B (6.53 MiB) | 20,816,014 B (19.85 MiB) | +13,964,846 B (+13.32 MiB) |

Measured 2026-12-20 on a 4-core x86_64 Linux VM (JDK 21, Android SDK 37.1) with `cd ondevice/android &&
./gradlew --no-daemon -Pandroid.injected.build.abi=<abi> :protoviewer:assembleRelease`, the size of
`protoviewer/build/intermediates/apk/release/protoviewer-release.apk`; "without" is the same command
on main before the module. `libmaplibre.so` (9.6 to 13.7 MB, stored uncompressed) is nearly all of it.
These are APK bytes, not Play's per-device download size, and not a row of `docs/benchmarks.md`:
it is a size, measured once, for the owner's condition, not a speed claim.

Not drawn on Android yet: `onCameraIdle` (the camera written back to `/data` at idle) and
`showUserLocation` (#4683), and the stamped app shell template (it links no HTTP stack by an explicit
rule and MapLibre brings OkHttp, so a map-capable template needs the owner's call, #4684). The
emulator checks are in the pull request of #4098 as exact steps and run after the merge.

## Not yet

The contract walk is complete; what is missing is the semantic modules AutoMobile runs after it
(file names are AutoMobile's, by the corpus groups they decide):

- strict policy: secure storage and the library boundary are ported (`policy.rs`: 20 `secure-storage-*`, 27 `strict-library-*`, 5 `share-secure-*`, `custom-shader-library`, plus 8 `realtime-review-secure-*`, 2 `realtime-review-host-*` and 2 `request-upload-secure-*`); the library's sensitive-sink taint (`sensitive_sinks.rs`, the 42 `library-sensitive/` fixtures) and sensitive platform modules (`platform.rs`, the 7 `library-modules/` fixtures) are too, the request action rules (`request_checks.rs`: URLs, forbidden and line-broken headers, bodies, `into`, `append`, keyed writes, data actions, generated values, reserved names) and the `storage.keys` cross references are ported, and the rest of `strict-*` (style polish, motion) belongs to the groups below
- the capability gate table is ported (`gates.rs`, `platform_gates.rs`: AutoMobile's 73 gates in its order, then the 40 it generates from `platformModules`; the refusal names the gate capabilities sorted, then the declared ones; 138 fixtures: 115 `strict-gate-*`, 12 `realtime-*`, 4 `routes-*`, 2 `request-upload-*`, 2 `glass-*`, `share-no-capability`, `adaptive-unsupported` and `custom-shader-without-capability`); the preflight-only capabilities (anchors, chromeless fullscreen, dead taps, the large budget) are not gates and are not computed
- platform calls are ported (`platform.rs`: the call table, declared modules, permissions and background modes, arguments, the share, `links.open` and `permissions.request` argument rules, `into`, user gestures, and the strict policy's share and map marker asset inventory; 217 fixtures: 93 `platform-*`, 43 `share-*`, 27 `notify-*`, 18 `open-*`, 12 `gesture-*` and 24 others); the platform root blocks are ported too (`platform_blocks.rs`, in AutoMobile's `ROOT_BLOCK_CHECKS` order: realtime channels with their URL, header, protocol, callback, `statusKey`, reconnect and route rules, the auth, commerce, location, sensors and notifications blocks, media players and queues, `videoPlayer`, `map`, `webView`, captions, `castButton`, `cameraPreview` and `requires`; 126 fixtures: 54 `realtime-*`, 32 `media-*`, 13 `webview-*`, 7 `camera-*`, 5 `map-*` and 15 others); so are the other platform uses (`platform.rs`, AutoMobile's `useError` in scan order: `platform.on` handlers against the module's events and the sensors block, `{platform}` reads and `{platform:/...}` placeholders against each module's state keys (realtime channels, media players, notification channels), `equals`/`notEquals` against the union of a key's per-platform values, `{event}` scope, the commerce catalog, camera preview and webView call rules, and reserved emit names; 53 fixtures: 32 `platform-*`, 5 `notify-*`, 3 `media-*`, 3 `sensors-*`, 2 `commerce-*`, 2 `realtime-*`, 2 `webview-*` and 4 others); the realtime, notifications and media call rules are too (`realtime.rs`, `notify.rs`, `media.rs`, slotted into `module_call_error`; the timer and chat scroll rules are `timers.rs` and `chat_scroll.rs`); the auth call rules are not
- state types are ported (`state_types.rs`, `check_pattern.rs`: controls against the state they bind, state actions, `setState` values against the controls a key drives, status and progress keys, validation checks and the portable pattern grammar, per repeat item; 194 fixtures: 84 `checks-*`, 21 `adaptive-*`, 11 `set-*`, 8 `text-*`, 6 `request-*`, 5 `slider-*`, 5 `bound-*` and 54 others); keys a repeat binds from a `derived` source are bound to the rows `derive` computes
- repeats and derived values are ported (`repeat.rs`, `derive.rs`, `template.rs`: placeholders against every item, bound state keys, nesting through a `field` source, sources and their item and cell limits, `repeat.key`, substituted text limits and the expanded node, image, effect, keyframe, loop and video budgets; derived reads, fraction bounds, `derived` sources and repeat `derive` name collisions; 90 fixtures: 17 `nested-*`, 11 `repeat-*`, 11 `derive-*`, 8 `substituted-*`, 7 `data-*`, 5 `linkify-*`, 5 `emit-*`, 4 `routes-*`, 4 `list-*` and 18 others); derived values are computed raw, never formatted
- the contract walk's object and table rules are ported (`object_rules.rs`, `strings.rs`: style polish v2, `tempo`, keyframe tracks, the `strings` tables, unique arrays comparing numbers by value), and so are routes (`routes.rs`: declared routes, `onBack`/`onEnter` loops, navigation params, `{route.x}` scope and pointer segments) and shared elements (`shared_element.rs`: zoom sources, `sharedKey` and `shared` pairs, repeat key templates, glass groups), after AutoMobile's bottom accessory exclusion; 121 fixtures: 32 `routes-*`, 26 `keyframes-*`, 23 `shared-*`, 18 `strings-*`, 6 `glass-*`, 6 `stack-patterns-*`, 5 `strict-style-polish-*` and 5 others
- placeholder findings are ported (`placeholders.rs`, `placeholders::lint`: a `{item.x}`, `{index}`, `{props.x}` or `{key}` in a display field the bindable-field scan does not bind, such as `chip.label`, `badge.text` and `textField.placeholder`, is reported by JSON path with the reason, at most 50 and never a refusal; wiring it into `show`'s answer is not done yet, as with the accessibility lint)
- strings, links and widget checks are ported (`strings.rs`, `links.rs`, `widgets.rs`, each where AutoMobile runs it: `{t:}` placeholders against the default table, `semantics`, inbound `links` tables and their `{link}` bindings, `linkify`, bar scroll targets, lazy list nesting and end triggers, scroll linked motion, `shimmer`, attention loops, keyframe triggers, charts and tooltip anchors; 60 fixtures: 11 `strings-*`, 8 `links-*`, 8 `scroll-motion-*`, 7 `chart-*`, 5 `tooltip-*`, 5 `list-*`, 5 `bar-scroll-*`, 4 `loop-*` and 7 others)
- request and data validation is ported (`request_checks.rs`), and so are the motion rules (`motion.rs`: `press` needs a pressable node, a zoomable image has no `onDoubleTap`, stagger plus transition delays within 600 ms) and the library's secure scan budget (`policy.rs`: 4194304 expanded UTF-8 bytes); the invalid corpus is fully matched and `corpus-baseline.txt` is empty
- a device-free runtime is in (`runtime.rs`: `Runtime` shows, patches, inspects, taps by node, types and awaits events on a fake clock, with no emulator or simulator; all 11 shared action traces pass in `tests/action_traces.rs`); it refuses `request`, `platform` and `scrollTo` actions and values read from a platform, event or clock by name. Not yet: an API method or device kind over it, and the optional Chromium driver (screenshot, tap by coordinates) the issue describes (#4061)
- component expansion (`use`), which patches refuse and `show` expands
- object key order: JSON objects here iterate sorted, AutoMobile's in authored order; it only decides which of two errors in one object is reported first. The string placeholder scan reads the spec text once more for the authored order (`order.rs`); every other check still iterates sorted, and a spec given as a decoded value has no authored order. `serde_json`'s `preserve_order` is not an option: it would reorder every JSON object the other crates write (pinned byte for byte in the API and MCP tests)

A new check goes where AutoMobile runs it (`validate.rs`, `semantic.rs`) with a unit test that fails first; the corpus baseline stays empty, so a fixture that stops matching is a regression to fix, not to list.
