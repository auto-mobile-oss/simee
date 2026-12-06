# Observe and watch: the wire format, v1

This is the contract for the UI observation service (epic #2112, this spec #2113): what simee's
`observe` and `watch` answer on Android and iOS, how a receiver applies a diff, and how AutoMobile reads
it. One resident reader per device produces it: on Android an `app_process` server holding
UiAutomation (#2104), on iOS an in-device accessibility helper (#2118). Nothing is installed in the
device or the app.

The first cut is Android's reader and its codec in `crates/sim-core/src/a11y/wire.rs` (#2104, PR
#2124). That code speaks the reader's own protocol, described in [The Android reader
protocol](#the-android-reader-protocol-first-cut). It does not yet produce everything this page
specifies; [Gaps in the first cut](#gaps-in-the-first-cut) lists each difference.

## Commands

The commands are `observe` and `watch`. They reach the CLI, the socket API and MCP through sim-api's
method table (#2121).

- `observe {device}`: one read of every window. When the reader can't run, `observe` fails and says
  why (another UiAutomation client holds the connection, the reader isn't built, the device isn't
  booted). There is no fallback reader in v1.
- `watch {device, cursor, wait_ms}`: a long poll on a cursor, the way `prefs_watch` works. simee keeps
  the reader's stream; `watch` answers the diffs after `cursor` at once if there are any, otherwise it
  waits up to `wait_ms` for the next one. The answer carries the cursor to pass next. A cursor simee no
  longer holds answers with a full `observe` frame instead of diffs. simee never pushes to a client
  that didn't ask.
- Android node actions are their own methods: `act {device, window, key, action, args}` runs an
  accessibility action on the node `key` of window `window`, and `global_action {device, action}`
  runs a global action (back, home, recents, notifications) (#2115).

## The envelope

Every `observe` answer is one envelope:

| Field | Type | Meaning |
| --- | --- | --- |
| `wire` | integer | The format version: `1` for this page. |
| `platform` | string | `android` or `ios`. |
| `device` | string | The device as simee names it (the AVD's serial or the simulator's UDID). |
| `seq` | integer | The reader's read counter. It grows by one per read; a diff's `base_seq` names one. |
| `captured_ns` | integer | When simee received the read, on the host's raw monotonic clock (`sim_hostclock::mono_ns()`). |
| `device_uptime_ms` | integer | The device's uptime when the read ended (Android `SystemClock.uptimeMillis()`). |
| `source` | string | The reader: `uiautomation` (Android) or `axserver` (iOS). |
| `read_ms` | integer | How long the read took on the device. |
| `display` | object | `{width, height, scale, rotation}` of the display the windows are on (see [Bounds and scale](#bounds-and-scale)). |
| `focus` | object or null | `{window, node}`: the window id and node key with input focus, or null when no node has it. |
| `windows` | array | Every window, topmost first (see [Windows](#windows)). |

## Bounds and scale

Every `bounds` is `{x, y, width, height}` in screen pixels, the same space `tap` takes and the same
shape as `a11y_tree`'s bounds. `display.width` and `display.height` are the display's size in pixels
as it is turned. `display.scale` is pixels per point: Android's density in dpi divided by 160, iOS's
screen scale. Dividing a pixel box by `scale` gives points. `display.rotation` is the number of
clockwise quarter turns from the natural orientation, 0 to 3 (Android's `Surface.ROTATION_*`).

## Windows

| Field | Type | Meaning |
| --- | --- | --- |
| `id` | integer | The window's id, stable while the window lives. Node keys are unique within it. |
| `kind` | string | `app`, `system`, `keyboard`, `alert`, `status_bar` or `overlay`. |
| `pid` | integer or null | The owning process, when the platform says. |
| `app` | string or null | The package (Android) or bundle id (iOS) of the window's content. |
| `bounds` | object | The window's box, in pixels. |
| `active` | boolean | The window the user is interacting with. |
| `hash` | string | The window's structural hash (see [Hashing](#hashing)). |
| `root` | node or null | The window's tree; null when the window has no content to read (one being torn down). |

On Android the kind comes from `AccessibilityWindowInfo.getType()`: `TYPE_APPLICATION` is `app`,
`TYPE_INPUT_METHOD` is `keyboard`, `TYPE_SYSTEM` and `TYPE_SPLIT_SCREEN_DIVIDER` are `system`,
`TYPE_ACCESSIBILITY_OVERLAY` and `TYPE_MAGNIFICATION_OVERLAY` are `overlay`. Android has no window
type for a dialog or the status bar, so `alert` and `status_bar` need more than the type (see the gaps).
On iOS the helper's window levels decide it (#2118).

## Nodes

A node is `sim_core::a11y::A11yNode` (the schema `a11y_tree` answers, `docs/api.md` "Accessibility
tree"), with two additions:

- `key` (string): the node's identity, unique in its window and stable while the element lives, so a
  node that moves or changes its text is one update, not a removal and an addition.
- `native` (object): fields only one platform has. Android puts its flag names in `native.flags`; iOS
  puts its traits in `native.traits`.

`id` stays the node's path in this read (`0.2.1`) and `order` its reading order; neither is an
identity across reads. Bounds are pixels, as above.

### Keys

- Android: the source node id, the view's accessibility id and virtual id as one 64-bit number in
  lowercase hex (`AccessibilityNodeInfo.getSourceNodeId()`, reached by reflection). When it can't be
  read, the key is `p` and the node's path (`p0.1.2`). A key already used in the window gets `#1`,
  `#2`, ... appended.
- iOS: the accessibility element's identity if spike S3 (#2117) shows it stays stable across reads;
  otherwise the node's path, its role and its identifier together. This page is updated when S3 lands.

### Android native fields

| `native` field | From |
| --- | --- |
| `key` | the node's key (the first cut puts it here; see the gaps) |
| `flags` | the set flag names: `clickable`, `long_clickable`, `focusable`, `focused`, `accessibility_focused`, `scrollable`, `checkable`, `checked`, `selected`, `enabled`, `password`, `editable`, `visible_to_user`, `heading`, `important`, `multi_line`, `content_invalid`, `dismissable`, `context_clickable`, `screen_reader_focusable`, `showing_hint`, `text_entry_key` |
| `class` | `getClassName()` |
| `resource-id` | `getViewIdResourceName()` |
| `package` | the node's package, else its window's |
| `state_description` | `getStateDescription()` (API 30+) |
| `error` | `getError()` |
| `pane_title` | `getPaneTitle()` (API 28+) |
| `tooltip` | `getTooltipText()` (API 28+) |
| `unique_id` | `getUniqueId()` (API 33+) |
| `range` | `{type, min, max, current}`; type 0 integer, 1 float, 2 percent |
| `collection` | `{rows, columns, hierarchical, selection_mode}` |
| `collection_item` | `{row, row_span, column, column_span, heading, selected}` |
| `input_type`, `live_region`, `max_text_length`, `drawing-order` | the numbers Android gives, when not 0 |

Actions are Android's names in snake case (`click`, `scroll_forward`, `set_text`); a custom action is
`custom:<label>`.

## Hashing

Each window carries a hash so a receiver can check that the tree it built from diffs is the tree the
reader saw. The rules:

- FNV-1a, 64 bits, from the fixed standard offset basis (`0xcbf29ce484222325`), never a per-process
  seed. Written as 16 lowercase hex digits.
- Over the window's own fields and then every node in tree order, with no depth limit. Each node
  contributes its fields in their wire encoding, bounds included, then its child count.
- The same tree gives the same hash on every host and in every process.

AutoMobile's iOS hasher is the example of what not to do: it is seeded per process, stops at depth 15
and leaves bounds out, so two processes disagree and a moved element hashes the same.

The reader also keeps a second hash that leaves bounds out, to tell an animation (boxes move,
structure doesn't) from a change. That one is internal and never sent.

## Diffs

`watch` answers diffs. A diff frame:

```json
{
  "wire": 1,
  "seq": 43,
  "base_seq": 42,
  "windows": {
    "added": [],
    "removed": [],
    "changed": [{ "id": 12, "hash": "…", "ops": [{ "op": "update", "key": "…", "node": {} }] }]
  }
}
```

- `added`: whole windows, in the shape of the envelope's `windows`.
- `removed`: ids of windows that closed.
- `changed`: per window, its new `hash` and a list of operations, applied in order:
  - `{op: "add", key, node}` and `{op: "update", key, node}`: the node's own fields, with `children`
    replaced by `child_keys`, the keys of its children in order.
  - `{op: "remove", key}`: the node is gone from this window.
- A window that changed too much is sent whole, in `added`, under its existing id; the receiver
  replaces it.
- A diff also carries `focus`, `display`, and the windows' order (`order`: every id, topmost first)
  whenever they changed.

A receiver applies a diff only to the frame whose `seq` is `base_seq`. It refuses, and keeps what it
had, when it doesn't hold that frame, when an operation names a window or node it doesn't have, when a
node's `child_keys` name a node that was never described, or when a window's recomputed hash doesn't
match. After refusing it asks for an `observe` and starts again from that. Applying a diff to its base
gives exactly the target frame.

## Debounce

The reader's timings follow AutoMobile Android's `HierarchyDebouncer.kt`:

- After an accessibility event, it waits 5 ms for more before reading.
- When a read's structural hash (bounds left out) is the same as the last one, the screen is taken to
  be animating, and the next read waits until 100 ms after that read.
- It reads on its own at most once every 250 ms.
- A diff is produced only when something changed.

## Versioning

The envelope and every diff carry `wire`. Within version 1, changes are additive only: a new field, a
new window kind, a new `native` field, a new action name. A receiver ignores fields it doesn't know.
Renaming, removing or changing the meaning of a field is version 2.

## Example: an observe frame

```json
{
  "wire": 1,
  "platform": "android",
  "device": "emulator-5554",
  "seq": 42,
  "captured_ns": 918273645501234,
  "device_uptime_ms": 183402,
  "source": "uiautomation",
  "read_ms": 18,
  "display": { "width": 1080, "height": 2400, "scale": 2.625, "rotation": 0 },
  "focus": { "window": 12, "node": "200000003a" },
  "windows": [
    {
      "id": 12,
      "kind": "app",
      "pid": 4211,
      "app": "com.example.notes",
      "bounds": { "x": 0, "y": 0, "width": 1080, "height": 2400 },
      "active": true,
      "hash": "5f0c2a9e1b7d3c48",
      "root": {
        "key": "7fffffff",
        "id": "0",
        "role": "group",
        "label": null, "value": null, "hint": null, "identifier": null,
        "bounds": { "x": 0, "y": 0, "width": 1080, "height": 2400 },
        "enabled": true, "focusable": false, "focused": false, "selected": false,
        "checked": null, "heading": false,
        "actions": [],
        "order": 0,
        "native": { "class": "android.widget.FrameLayout", "package": "com.example.notes", "flags": ["enabled", "visible_to_user"] },
        "children": [
          {
            "key": "200000003a",
            "id": "0.0",
            "role": "text_field",
            "label": null, "value": "Groceries", "hint": "Title", "identifier": "com.example.notes:id/title",
            "bounds": { "x": 42, "y": 210, "width": 996, "height": 147 },
            "enabled": true, "focusable": true, "focused": true, "selected": false,
            "checked": null, "heading": false,
            "actions": ["focus", "click", "set_text"],
            "order": 1,
            "native": {
              "class": "android.widget.EditText",
              "resource-id": "com.example.notes:id/title",
              "package": "com.example.notes",
              "flags": ["clickable", "focusable", "focused", "enabled", "editable", "visible_to_user"],
              "input_type": 16385
            }
          }
        ]
      }
    }
  ]
}
```

## Example: a watch diff

The user types one more letter into the title field above.

```json
{
  "wire": 1,
  "seq": 43,
  "base_seq": 42,
  "windows": {
    "added": [],
    "removed": [],
    "changed": [
      {
        "id": 12,
        "hash": "a41d07c3e95b2f10",
        "ops": [
          {
            "op": "update",
            "key": "200000003a",
            "node": {
              "key": "200000003a",
              "id": "0.0",
              "role": "text_field",
              "label": null, "value": "Groceriess", "hint": "Title", "identifier": "com.example.notes:id/title",
              "bounds": { "x": 42, "y": 210, "width": 996, "height": 147 },
              "enabled": true, "focusable": true, "focused": true, "selected": false,
              "checked": null, "heading": false,
              "actions": ["focus", "click", "set_text"],
              "order": 1,
              "native": {
                "class": "android.widget.EditText",
                "resource-id": "com.example.notes:id/title",
                "package": "com.example.notes",
                "flags": ["clickable", "focusable", "focused", "enabled", "editable", "visible_to_user"],
                "input_type": 16385
              },
              "child_keys": []
            }
          }
        ]
      }
    ]
  }
}
```

## Mapping to AutoMobile's node fields

AutoMobile's `ViewHierarchyNode` (its `src/models/ViewHierarchyResult.ts`) is flat on Android and
nests attributes under `$` from iOS CtrlProxy; its booleans arrive as the strings `"true"` and
`"false"`. A converter from this format fills it so:

| AutoMobile | From this format |
| --- | --- |
| `text` | `label`; for a `text_field`, `value` (Android puts a field's text in `value`) |
| `content-desc` | Android `label` when it came from the content description (see the gaps) |
| `value` | `value` |
| `resource-id` | `identifier` |
| `class` | `native.class` (Android), `role` (iOS) |
| `hint-text` | `hint` |
| `bounds` | `{left, top, right, bottom}` from `bounds`; on iOS divided by `display.scale` to give points, on Android left in pixels |
| `clickable` | `"true"` when `actions` holds `click` or `native.flags` holds `clickable` |
| `enabled`, `focusable`, `selected`, `checked` | the booleans, as `"true"`/`"false"`; null leaves the field out |
| `checkable` | `"true"` when `checked` isn't null |
| `scrollable` | `"true"` when `native.flags` holds `scrollable` or an action starts with `scroll` |
| `heading` | `"true"` when `heading` is true |
| `pane-title` | `native.pane_title` |
| `actions` | `actions` |
| `node` | `children`, converted the same way |
| `displayId` | the window's display (see the gaps) |

AutoMobile's own bounds are pixels on Android and points on iOS, so only iOS divides by the scale.

## The Android reader protocol (first cut)

This is what PR #2124 implements: the protocol between the Android reader and simee, in
`crates/sim-core/src/a11y/wire.rs` (codec and screen model), `crates/sim-android/native/SimeeUi.java`
(the server) and `crates/sim-android/src/ui.rs` (the client). It is internal; the envelope above is
what simee answers.

- Transport: the abstract socket `simee-ui`, reached by `adb forward tcp:0 localabstract:simee-ui`.
  A frame is a 4-byte big-endian length and that many bytes of UTF-8 JSON, both ways; a client
  refuses a frame over 64 MiB.
- Requests: `{"op": "observe" | "watch" | "unwatch" | "ping" | "release"}`.
- Answers carry `t`: `observe` (a whole screen), `diff`, `pong {up}`, `unwatched`, `released`, and
  `error {code, msg}` with `code` `busy` (another UiAutomation client holds the connection),
  `extract` or `bad_request`.
- A screen frame's head: `seq`, `up` (device uptime in ms), `ms` (read time in ms), `api` (the SDK
  level), `displays` (`[{id, w, h, rot, dpi, name?}]`), `focus {input, a11y}` (each `{w, k}` or
  null) and `ime` (the input method's window id or null). Then `windows`, topmost first.
- A window: `id`, `type` (`application`, `input_method`, `system`, `accessibility_overlay`,
  `split_screen_divider`, `magnification_overlay`), `layer`, `b` (`[left, top, right, bottom]` in
  pixels), `active`, `focused`, `display`, `pkg`, `title`, `a11y_focused`, `pip`, and `root`.
- A node, with short names because a tree is thousands of nodes: `k` (the key), `cls`, `text`,
  `desc`, `hint`, `id` (resource id), `err`, `sd`, `pane`, `tip`, `uid`, `pkg` (only when it differs
  from the window's), `b`, `f` (flag bits), `a` (actions), `range`, `coll`, `item`, `it`, `lr`,
  `max`, `z`, and `c` (children). Empty text fields are left out. Reading stops 256 levels deep.
- A diff: the head, `base` (the `seq` it applies to), `order` (every window id after the change),
  `windows` (windows added or whose fields or root changed, with `r`, the root's key), `gone`
  (windows closed), `nodes` (each added or changed node with its window `w`, its own fields and
  `ck`, its children's keys) and `drop` (`{w, k}` of nodes removed from windows that remain).
- `Screen` keeps windows and nodes by key while watching. `Screen::apply` refuses a diff whose `base`
  isn't its `seq`, or that leaves a window reaching a node never described or reaching one twice,
  and keeps what it had. `Screen::diff` gives the diff between two screens, and applying it gives the
  second.
- The first `watch` answer is a whole `observe` frame; diffs follow. When a second client starts
  watching, the server reads again, sends the others a diff to that read, and sends the newcomer the
  read whole.
- `to_a11y` turns a snapshot into one `A11yNode` tree: an `application` root, one `group` per window
  (bottom first) with `native.window_id`, `window_type`, `layer`, `active`, `display-id`, `package`
  and `ime`, and each window's nodes under it. The root's `native` has `rotation`, `package` (the
  focused app), `seq` and `uptime_ms`.
- Debounce: 5 ms, 100 ms and 250 ms as in [Debounce](#debounce). Its structural hash is FNV-1a 64
  from the standard offset basis over the whole screen, bounds left out.

## Gaps in the first cut

Where #2124's code and this spec differ. Each needs a code change before the contract holds.

1. There is no envelope type. Nothing in `wire.rs` produces `wire`, `platform`, `device`,
   `captured_ns` or `source`; `to_a11y` folds windows into one `A11yNode` tree instead of a
   `windows` array. `read_ms` and `device_uptime_ms` exist only as the reader's `ms` and `up`.
2. No `wire` version field anywhere. The server's `version` is its source hash, which only keeps a
   stale dex from running.
3. `display` is a list of displays with `dpi` and no `scale`; the spec has one `display` with
   `scale`. Multi-display reads need either a `display` per window or a list in the envelope.
4. Window `kind` is Android's type name (`application`, `input_method`, ...), not the shared kinds.
   `alert` and `status_bar` can't come from the type alone; the rule for them is undecided.
5. Windows have no `pid` (AccessibilityWindowInfo doesn't give one) and no `hash`.
6. `focus` is `{input, a11y}`, each `{w, k}`; the spec has one `{window, node}`. Where accessibility
   focus goes is undecided.
7. The node's key is `native.key` after `to_a11y`, not a top-level `key`.
8. The hash leaves bounds out, covers the whole screen rather than each window, stops with the tree
   at 256 levels, and is never sent, so a receiver can't check a tree it built from diffs.
9. The diff shape differs: flat `nodes` upserts and `drop` refs across windows, `gone`, `order` and
   `base`, instead of `windows {added, removed, changed: [{id, hash, ops}]}` and `base_seq`. There is
   no add/update distinction and no whole-window resend for a window that changed too much.
10. The cursor `watch {device, cursor, wait_ms}` isn't there: the reader pushes on a socket, and
    `sim_android::ui::Watch::next` reads the next diff. The API layer (#2121) owns the cursor.
11. `to_a11y` keeps `content-desc` or `text` in `label`, not both, so a node with both loses its
    text; AutoMobile reads both fields.
12. `rotation` is reported per display as a quarter-turn count and on the root as `native.rotation`;
    the envelope has none.
13. iOS: nothing yet (#2117, #2118); `source: "axserver"`, `native.traits` and the iOS key rule are
    unimplemented.
