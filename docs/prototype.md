# Prototype specs (`simee-prototype`)

`crates/sim-prototype` is a pure-Rust port of AutoMobile's prototype spec host logic
(`src/features/prototype/*`), so simee can validate, patch and track a spec without a Node
process. It has no device code and no FFI; `sim-api`'s `prototype` method shows what it accepts on a
device, and `prototype_export` writes it as Compose or SwiftUI code.

| Piece | Module | What it does |
| --- | --- | --- |
| Validator | `validate`, `semantic`, `policy`, `platform`, `state_types`, `check_pattern`, `contract`, `budget` | Walks the shared contract (`contract/prototype-spec-contract.json`) and reports the first error with a JSON path, in the order every host reports it. |
| Limits | `contract`, `validate` | 1 MiB to show (4 MiB in a bundle or a saved prototype, below), 2000 nodes per rendered screen (10000 per spec), depth 24, and the rest of the contract's `limits`; `large_budget` selects the budget a runtime advertising `prototype_large_budget_v1` raises. |
| Capability gates | `capability` | A gate names a capability and finds the fields that need it. `ValidationOptions::supported_capabilities` refuses a spec the renderer cannot draw: `$`: `Unsupported capabilities: a, b`. |
| Patches | `patch` | `add`, `replace`, `remove`, `test` on `/data` and `/state`, and `replaceNode`. Pure and atomic; at most 64 ops; the first error in op order wins. |
| Revisions | `revisions` | The specs the host saw land, per id: the first show is 1, each show or landed patch adds one, 20 kept per id, 32 MiB overall, session filters. |
| Conflicts | `conflict` | A host `/data` patch after a device data write needs a `baseRevision`, and conflicts when a newer write touched an overlapping path (`DataPatchGuard`); `parse_patch_reply` keeps the well-formed fields of a device's answer. |
| Events | `events` | One bounded buffer (64) per session, device and prototype; the high-water sequence drops duplicates and late arrivals; delivery is destructive and filtered. |

## Share bundles and saved prototypes

A share bundle is a zip (`bundle`), a saved prototype a directory (`saved`). Rust, Kotlin
(`ondevice/android/protocol`, `prototype-saved`) and Swift (`ondevice/ios/prototype-agent`) read
them with the same limits and refuse them with the same codes; the cases in
`ondevice/test/fixtures/prototype-bundle` run in all three.

| What | Limit |
| --- | --- |
| `spec.json` | 4 MiB (4,194,304 bytes), the spec size of `prototype_large_budget_v1`, whose data and list limits apply too |
| `bundle.json` | 64 KiB |
| Images and fonts | 4 MiB an image, 2 MiB a font, 16 MiB together |
| Media, one file | 64 MiB; captions 256 KiB (262,144 bytes) |
| Media, one bundle | 16 files, 128 MiB together: the live upload's limits (`ondevice/schemas/prototype-asset-contract.json`) |
| Entries | 52: 36 that are not media, plus 16 media files |
| Expanded, and the zip itself | 148 MiB plus 64 KiB (155,254,784 bytes): images and fonts, the spec, the manifest and media |

A media file is `media/<sha256>.<ext>`, with `mp4`, `webm`, `m4a`, `mp3`, `ogg` or `vtt` for its
type. In a bundle it is stored, never deflated (`method_unsupported`), so a reader hashes it where it
lies and never inflates it. Media doesn't count toward the 100 to 1 compression ratio.

A bundle with media says `bundleFormatVersion` 2 and lists its files under `media`; a saved prototype
says `formatVersion` 2. Without media both are version 1 with no `media` key, as before, so older
readers still open them. Version 1 with `media`, and version 2 without any, are `manifest_invalid`.

The spec decides which files a bundle carries: every asset a player, a queue or a caption track names,
and as images its posters and queue artwork. A `media:` id (the device's own library) and an id with a
`{placeholder}` name no file. One that is missing is `asset_missing`, one that nothing names is
`unreferenced_asset`.

What this doesn't do:

- `show` and `prototype_export` still take a spec of at most 1 MiB, on both platforms. `save` takes
  4 MiB and is Android only. The iOS viewer loads and shares a larger spec, but reports its size
  instead of drawing it.
- No renderer plays a saved prototype's media yet. CtrlProxy keeps the files with the prototype, but
  neither viewer app (ProtoViewer on Android, the prototype library on iOS) has the `media` module, so
  both refuse to import a spec that uses it, as they did before.
- ProtoViewer reads a bundle of at most 20 MiB plus 64 KiB, the limit without media, because it holds
  what another app or a link sends it in memory.
- Each viewer's library holds 100 MiB, so a bundle near the media limit wouldn't fit in one.
- The node, image and depth limits are unchanged. Nobody has measured a renderer at ten times them
  (#4054).

## Showing one on a device

`prototype` has the same actions and answers on both platforms; what draws the spec differs:

| | Android | iOS simulator |
| --- | --- | --- |
| Drawn by | the CtrlProxy app, over any app | the prototype agent, in a window over the app it was inserted into |
| Start with | `ctrlproxy {action: install}`, then `enable` | `prototype_launch {bundle_id}` on your own app, from the same server |
| Reached over | CtrlProxy's WebSocket, forwarded by `adb` | a loopback socket with a token per launch |
| At a time | several | one: a new one takes its place |
| `save`, `list_saved`, `delete_saved` | yes | no: nothing keeps a prototype without the app |
| `assets` | images, fonts, shaders, video, audio, captions | images |

Both dismiss what they show when the server's connection closes, so run a `simee serve` (or
`simee mcp`) for as long as the prototype should stay.

### Requests and channels through the host

A `request` action and a channel are made by the host unless the spec says `via: "device"`. simee makes
them on both platforms, from the server that showed the prototype, while it is shown:

- **HTTP** with the spec's method, headers and body, up to 5 redirects (another origin gets none of the
  spec's headers, and `https` never leads to `http`), 256 KiB of response, 10 s unless `timeoutMs` says
  otherwise (30 s at most), 4 at a time per device. A JSON response arrives as JSON, anything else as text.
- **Channels**: WebSocket and server-sent events, 8 open per device, messages up to 64 KiB. A WebSocket is
  pinged every 25 s. The device opens a lost channel again, resuming an event stream with `Last-Event-ID`.
- **Destinations**: public addresses, and private ones except the ports of AutoMobile's daemon and
  CtrlProxy. `localhost`, loopback and link-local addresses are refused (`blocked_destination`), so a
  server on this Mac is reached by its address on the local network. A name is resolved once, and every
  address it gives must be allowed.

### Mock backends

`define_backend` gives a prototype a server without one: simee answers what the spec sends to
`https://<backend_id>.mock.automobile.invalid` (`wss://` for a WebSocket) in its own process, with no
address looked up and nothing sent. The definitions are AutoMobile's, and plain data:

```json
{"action": "define_backend", "backend_id": "chat", "definition": {
  "collections": {"messages": [{"id": 1, "room": "general", "text": "Hi"}]},
  "rooms": [{"path": "/rooms/:id", "relay": true}],
  "broadcasts": {"messages": {"room": "/rooms/{item:/room}", "frame": {"type": "message", "message": "{item}"}}},
  "actors": [{"on": {"route": "POST /messages"}, "afterMs": 800,
              "do": [{"append": "messages", "value": {"room": "general", "text": "On it!"}}]}]
}}
```

- **Collections** answer like json-server: `GET` with filters, `q`, `_sort`, pages and cursors, and `POST`,
  `PATCH`, `PUT` and `DELETE`, which change what later requests see. **Routes** give a fixed answer and win over
  collections; **faults** fail every nth request or a share of them; `latencyMs` delays each. With a `seed` the
  same requests get the same delays and faults.
- **Rooms** hold the WebSockets and event streams open to their path: `onConnect` greets, `timeline` sends
  scripted frames, `echo` and `relay` pass on what a client sends. A write to a collection with a **broadcast**
  is sent to a room. `publish {backend_id, room, frame}` speaks to a room as the other side.
- **Actors** write to collections some time after a request, or every so often. As in AutoMobile an actor's
  write is not broadcast.
- `backend_log {backend_id, since}` lists the requests answered and the frames seen, the latest 200.

A device has up to 16 backends of up to 1 MiB each. They are kept until `clear_backend`, a new definition of
the same id, or the end of the server; `mock_backends` on `show` defines them along with the prototype.
`status` lists their ids. Only what goes through the host reaches them, so not `via: "device"`.

## Simulating what the device reports

`prototype {action: simulate}` gives a shown prototype what a device would, without changing the
device. It works the same way on Android and on iOS simulators:

| `simulate` | Effect |
| --- | --- |
| `event: battery.changed`, `power.changed`, `audio.changed`, `connectivity.changed` with some of the module's values | `/platform/<module>` shows them, over the device's own, and the handler runs |
| `event: location.updated` with `latitude` and `longitude` (and any of the fix's other fields) | `/platform/location` shows the fix, `location.request` answers with it, permission or not; the event carries only `accuracyM` and `approximate`, as a real one does |
| any of these with `data: {}` | back to the device's own readings |
| `event: sensors.shake`, `biometric.attemptFailed` with `data: {}` | the handler runs |
| `event: realtime.frame` with `channel` and `data` | the frame arrives on that channel |
| `call` with `outcome: {result}` or `{error}` | the next such call gets that answer |

A simulated value holds over later readings of the device, in that prototype alone, until `{}` or the
next `show`. `status` reports the module's mode as `simulated`, and events and call results made
this way carry `simulated: true`. A value the module doesn't have, or one out of range, is refused and
changes nothing.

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

## One data source for a list and its detail screen

A `derive` entry over a `collection` can end in `reduce: {"op": "first", "field": "title"}`: that
field of the first row left after `where`, `sort` and `limit`, as it is in the data.

```json
"derive": {
  "title": {
    "collection": {
      "of": { "data": "/orders" },
      "where": [{ "field": "id", "op": "eq", "value": { "state": "selected" } }]
    },
    "reduce": { "op": "first", "field": "title" }
  }
}
```

- `{derived:title}` reads it in text, `{"derived": "title"}` in conditions, event context and
  request values, and `format` applies.
- A field that is an array of rows can be a repeat's source: `"items": {"derived": "lines"}`.
- No matching row, or a row without the field, gives no value: empty text, no rows, and
  `{"derived": "title", "empty": true}` holds.
- It needs `prototype_derive_first_v1` (and `prototype_derive_v1`).

`testdata/prototype-spec/valid/derive-first-detail.json` is a whole example.

## The corpus

`crates/sim-prototype/testdata/prototype-spec/` is AutoMobile's shared corpus, copied at commit
`c3d9a7e29f26e7e1395431c38a91af09bd82b7b8` (`NOTICE.md` has the license), plus simee's own `derive-first-*`; `ondevice/`
links to it and to the contract, so both sides read one copy (#4056). It holds 496 valid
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

## The on-device models

After changing the contract, run `cargo xtask prototype-models`: it rewrites the Kotlin and Swift models
`ondevice/` commits (`PrototypeSpecModels.generated.kt` and `.swift`), and a test in `xtask` fails when
either is stale. `xtask/src/prototype_models/selection.rs` says which definitions become models.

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
