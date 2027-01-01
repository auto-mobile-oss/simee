# Observe and watch: the wire format, v1

This is the contract for the UI observation service (epic #2112, this spec #2113): what simee's
`observe` and `watch` answer on Android and iOS, how a receiver applies a diff, and how AutoMobile reads
it. One resident reader per device produces it: on Android an `app_process` server holding
UiAutomation (#2104), on iOS an in-device accessibility helper (#2118). Nothing is installed in the
device or the app.

The first cut is Android's reader (#2104, PR #2124), which speaks this format itself since #2113:
`crates/sim-android/native/SimeeUi.java` sends v1 frames, and `crates/sim-a11y/src/wire.rs`
holds the typed frames, the hash and the receiver that applies diffs. [The Android reader
protocol](#the-android-reader-protocol-first-cut) describes the transport between them; [Gaps in the
first cut](#gaps-in-the-first-cut) lists what still differs from this page.
On iOS the helper answers in its own JSON (`sim_core::a11y::ios_ax`), and simee builds the v1 frames
on the host (`sim_core::a11y::ios_wire`, #2180) and their diffs (`wire::Frame::diff`).

## Commands

The commands are `observe`, `watch` and `observe_stop`. They reach the CLI, the socket API and MCP through sim-api's
method table (#2121).

- `observe {device, automation?, backend?, view?, display?, supplement?, stock_timeout_ms?}`: one read of every window,
  answered as an observe frame ([The envelope](#the-envelope)) with `backend_used`. On Android,
  `display` (an id, `active` or `all`) cuts the frame to [one display's windows](#one-display-android),
  `view: automobile` answers AutoMobile's view ([Android](#automobiles-view-android), of one display;
  [iOS](#automobiles-view-ios), which takes no `display`) instead
  of every window as read, and `supplement: true` merges a `uiautomator dump`'s nodes into a window the reader
  couldn't read ([Supplementing from uiautomator](#supplementing-from-uiautomator)). `backend: native` is the resident reader and
  `auto` runs it first. Android's `backend: stock` is `uiautomator dump`, converted to the same
  frame ([The stock path](#the-stock-path-android)); `auto` reads it only when the reader can't
  start on the device (`unsupported`, `not_built`), with `fallback_reason` saying why, and answers
  any other failure of the reader with its [code](#errors). iOS's `backend: stock` answers
  `unsupported` and says what the stock tool lacks (`simctl` has no accessibility tree, no
  interface orientation and no per-process read errors), before anything is read.
- `automation` (iOS, on `observe` and `watch`): left out, the call turns the device's automation
  mode on (without it the helper reads no windows) and holds it until the reader stops, which puts
  it back ([Automation mode](#automation-mode-ios)). Where another simee process already asserts
  it, the runtime can't set it, or simee has no state directory (no `HOME` and no
  `SIMEE_STATE_DIR`), the call reads as it is. `assert` does the same but fails with
  `busy` (or the runtime's error) there instead, and is a set; `off` (`report` is its older name)
  never sets it. Android has no automation mode: it refuses `assert` and ignores the rest.
- On Android each read asks the app for its tree as it is now: the framework's node cache is dropped first,
  because it can keep a tree read while a busy app was still updating.
- `watch {device, cursor?, wait_ms?, stop?, kinds?, view?, display?, automation?}`: a long poll on a cursor, the way
  `prefs_watch` works (see [Watching](#watching)), with the transient UI after the cursor beside the
  frames (see [UI events](#ui-events)). simee keeps the reader's stream; `watch` answers the frames after `cursor` at
  once if there are any, otherwise it waits up to `wait_ms` for the next one. simee never pushes to a
  client that didn't ask.
- `observe_stop {device}`: stops the device's reader and gives back what it holds (on Android, the
  device's one UiAutomation connection, so `uiautomator dump`, instrumentation tests and AutoMobile
  can connect; on iOS the helper, which puts back the switches an assert changed before the call
  answers). The device's watch feed ends: its cursor answers `ended: true`, with no `error`.
  It answers `{stopped, watch_ended}`, whether a reader and a feed were running; the next `observe`
  or `watch` starts the reader again. A set: repeating it stops nothing more.
- Node actions are their own methods (#2115): `act {device, window, key, action, args?}` runs an
  accessibility action on the node `key` of window `window`, `global_action {device, action}` runs a
  global action (back, home, recents, notifications...), and `hit_test {device, x, y, display?}`
  finds the node at a pixel. See [Actions](#actions). Android's `act` takes `backend` too: `stock`
  acts through `input` ([The stock path](#the-stock-path-android)). iOS's `act` and `global_action`
  are in [Actions on iOS](#actions-on-ios); `hit_test` also works on iOS.

### Which devices

Android's reader needs only adb and the shell user, so it runs on any device adb reaches (#2116):

| Device | How `device` names it |
| --- | --- |
| An AVD simee's `emu` runs | the AVD's name, `booted`, or its `emulator-<port>` serial |
| An AVD the stock SDK emulator runs | the same: the AVD's name, `booted`, or its `emulator-<port>` serial |
| A physical phone or tablet (USB, or `adb connect` over Wi-Fi) | its adb serial, exactly as `adb devices` prints it (case doesn't matter) |

- A physical device is named by serial only, never by its model; `adb devices` lists the serials
  (`devices` doesn't list phones yet, #2502). simee asks only an adb server that is already
  running (a serial lookup never starts one), so run `adb devices` once first (with `ADB_SERVER_SOCKET` or `ANDROID_ADB_SERVER_ADDRESS` set, the server is remote and adb is asked as before). One adb lists but can't use (`unauthorized`,
  `offline`, `no permissions`) answers `not_booted`, saying to run `adb devices` and accept the
  debugging prompt on the device.
- Nothing is installed: the reader's dex goes to `/data/local/tmp` and runs as shell through
  `app_process`, on an emulator and a phone alike. A phone runs it through the host's `adb`
  binary; simee's own adb client is for `emu`'s devices.
- Physical devices are unverified past stock Android: an OEM build whose SELinux policy stops
  shell from running `app_process` out of `/data/local/tmp`, or that changed the hidden
  `UiAutomationConnection`, fails with the reader's own reason ([Errors](#errors)).
- iOS, tvOS, watchOS and visionOS: simulators simee's backend runs, by UDID, name or `booted`; see
  [Apple TV, Apple Watch and Vision Pro](#apple-tv-apple-watch-and-vision-pro).

### Errors

`observe` and `watch` fail the way every sim-api method does, with an error whose message starts with
a code and a colon (`busy: ...`), so a client can tell the cases apart:

| Code | Meaning |
| --- | --- |
| `busy` | Another client holds the platform's accessibility connection (on Android, another UiAutomation client such as uiautomator or an AutoMobile accessibility service; on iOS, another simee process asserts the device's automation mode). |
| `not_booted` | The device isn't running, or hasn't finished booting. |
| `not_built` | The reader isn't built or can't be put on the device (on Android, its dex is missing or stale; on iOS, the helper can't be compiled for the device's SDK). |
| `unsupported` | This device has no reader yet (the platform, the OS version or the form factor). The message says what is missing. |
| `extract` | The reader ran but the read failed. The message carries the reader's reason. |
| `stale` | `act` only: the window or the node key it names is gone, and nothing was performed. Observe again. |
| `ambiguous` | `act` only: the connection failed after the action was sent (on iOS, a text edit failed after its first key reached the device), so it may or may not have run. Observe before sending it again; never retry blindly. |

Bad parameters are the API's usual refusal and carry no code.

## Part of the frame

`observe`'s `scope` (#4778, AutoMobile's `observe.scope`) answers less of the screen. It has three parts, applied in this order:

| Part | Keeps |
| --- | --- |
| `focus: true` | the windows of the app in front: no status bar, keyboard or system window |
| `focus: <selector>` | the element (the selectors `tap` takes, docs/api.md) and what is below it |
| `region: true` | what touches the main display without its system bars (iOS: its safe area) |
| `region: {x, y, width, height}` | what touches the rectangle, in the display's pixels |
| `region: {x1, y1, x2, y2}` | the same, with corners from 0 to 1 |
| `overview: true` | containers, named nodes and controls, with `key`, `id`, `role`, `label`, `identifier`, `bounds` and `actions` only |

A region keeps a node's ancestors, and a node with no bounds. An overview's node says in `omitted_descendants` how many nodes
below it were left out. The answer adds `scope`: `applied`, `nodes_before`, `nodes_after`, and the `app` or `region` used. Node
keys stay the reader's, so `act` takes them; a window's `hash` is still the whole window's. On the command line:
`simee observe <device> --focus app --region content --overview`.

## Suggested actions

`observe`'s `suggest: N` (#4785, 1 to 50; AutoMobile's `identifyInteractions`) adds `suggestions`: the N likeliest things to do on
the main display, best first.

```json
{"type": "toggle", "label": "Use location", "confidence": 0.85, "method": "tap",
 "params": {"selector": {"elementId": "android:id/switch_widget"}, "ensure_checked": false}, "window": 30, "key": "..."}
```

- `method` with `params` and the device does it. Each selector is looked up in the frame before it is suggested, by the
  rules the call uses, so it reaches the element and nothing covers it. A text field's selector is `type`'s too.
- `type` is `input`, `toggle` (`ensure_checked` is the state it isn't in), `scroll`, `navigation` (a tab, a link, or a word
  such as `next` or `settings` in the text or id) or `action`. The words are English, as AutoMobile's are.
- `confidence` is AutoMobile's score: 0.4, plus 0.2 for clickable, 0.15 for scrollable, 0.15 for a text, 0.1 for an id and 0.05
  for a description, with a floor per type. It ranks; it is not a probability. Equal scores keep reading order.
- Left out: disabled controls, controls with no text, description or id, the keyboard and the system bars, and everything
  under a dialog.
- `label` is the text, or the id where there is none; null for a list with neither.

The suggestions come from the whole frame, so a `scope` can cut the tree beside them:
`simee observe <device> --suggest 5 --overview`. AutoMobile's predictions from its navigation graph have no counterpart here.

## A picture of the frame

`observe {screenshot: true}` adds `screenshot`: `{png, width, height, captured_ns, seq, skew_ms}`, the main
display as `screenshot` gives it, taken as soon as the read has ended. No platform hands over the tree and
the pixels in one capture, so the two are not the same instant: `captured_ns` is when simee had the pixels, on
the clock of the frame's own `captured_ns`, `skew_ms` is the time between the two, rounded up, and `seq` is the frame's.
A screen that changes within `skew_ms` can differ between the tree and the picture. `supplement` reads its
dump first, so the picture is 1 to 2 s later. Over MCP the picture is an image block and a `uri`
([mcp.md](mcp.md#large-results-and-host-files)).

`watch {screenshot: true}` adds the same to each answer that has a frame, of its last one. A `display` other than 0
is refused with `screenshot`: call `screenshot` for that display.

## Actions

`act`, `global_action` and `hit_test` (#2115) go through the device's reader and the connection
`observe` keeps, so UiAutomation's nodes act without an accessibility service.

- `act {device, window, key, action, args?, expect?}`: `window` is a window's `id` and `key` a node's
  [key](#keys), as an observe frame or a diff gives them. `action` is a name the node's `actions`
  lists ([Android native fields](#android-native-fields)): `click`, `long_click`, `focus`,
  `clear_focus`, `select`, `accessibility_focus`, `scroll_forward`, `scroll_backward`, `set_text`,
  `set_selection`, `expand`, `collapse`, `dismiss`, `copy`, `paste`, `cut`, `show_on_screen`,
  `scroll_up`/`down`/`left`/`right`, `page_up`/`down`/`left`/`right`, `ime_enter` and the rest;
  `custom:<label>` or `custom:<id>` for a custom action (by its label first, then its numeric id,
  which never names a standard action: `custom:16` is not `click`);
  or `clear_text`, which is `set_text` with an empty text. Arguments, checked before anything is
  sent (`sim_core::a11y::act`): `set_text {text}`, `set_selection {start, end}`,
  `scroll_to_position {row, column}`, `set_progress {value}`, `next_at_movement_granularity` and
  `previous_at_movement_granularity {granularity: character|word|line|paragraph|page,
  extend_selection?}`, `next_html_element` and `previous_html_element {element?}`,
  `scroll_in_direction {direction: up|down|left|right|forward|backward}`, `press_and_hold
  {duration_ms?}`, `move_window {x, y}`. Any other argument is refused.
- iOS (#2434) runs `set_text`, `append_text` and `clear_text` with simee's HID input (a tap to
  focus, Cmd+A and Delete, the text typed as `type` types it) and reads the value back: the answer
  adds `value` (null for a secure field), `secure` and `verified`. `stale` is answered only before a
  key reaches the device. After that, a failure partway is `ambiguous`, and a field gone from the
  screen or unreadable once the text is typed answers `value: null`, `verified: false` and a
  `warning`. `verified: false` means the edit ran: observe, and don't send it again, or the text
  is typed twice. A secure field's text that had to be pasted is taken off the pasteboard after.
- The answer is `{accepted, offered, window, key, action}`: `accepted` is what
  `AccessibilityNodeInfo.performAction` returned (the framework took the action), `offered` whether
  the node listed it. A standard action the node doesn't list is still tried and usually answers
  `accepted: false`; a custom action the node doesn't have answers `accepted: false, offered: false`.
  `simee act` prints the answer, then exits 1 when it says `accepted: false` (the API's answer is unchanged), so `simee act ... && next` stops on a refusal (#4190).
- Stale keys: the reader finds the node by walking the window's tree in the order an observe read
  does and giving keys the same way. When the window is gone, or the window has no node with that
  key, `act` fails with `stale: ...` and performs nothing. A key names a View, not what it shows:
  a list that recycles its rows (RecyclerView, ListView, Compose's lazy lists) keeps a row's View,
  and so its key, when it rebinds the row to other data, so after a scroll the key a caller saw on
  "Battery" can name the same row now showing "Network". **Without `expect`, `act` acts on that
  recycled row.** A path key (`p0.1.2`, used when the source node id can't be read) names a
  position, so it has the same limit for any replaced node.
- `expect {label?, value?, identifier?}`: what the node must still show, each field a string or
  null exactly as the observe frame gave it (null: the node has none). The reader compares each
  named field with the node the key names now, before performing, and answers `stale: ...` when
  any differs; nothing is performed. Pass the node's `label` (or `identifier` for an id-unique
  view) when acting on a row of a list that scrolls.
- `global_action {device, action}`: `back`, `home`, `recents`, `notifications`, `quick_settings`,
  `power_dialog`, `toggle_split_screen`, `lock_screen` (API 28), `take_screenshot` (28),
  `keycode_headsethook`, `accessibility_button`, `accessibility_button_chooser`,
  `accessibility_shortcut`, `accessibility_all_apps`, `dismiss_notification_shade` (31), `dpad_up`,
  `dpad_down`, `dpad_left`, `dpad_right`, `dpad_center` (33), `menu`, `media_play_pause` (36),
  through `UiAutomation.performGlobalAction`. It answers `{accepted, action}`; a device older than
  the action answers `accepted: false`.
- `hit_test {device, x, y, display?}`: one observe read, then the topmost window (highest `layer`)
  on the display (0 unless given) whose bounds hold the pixel, then its deepest node holding it
  whose `native.flags` has `visible_to_user` (Android only: an iOS node's `flags` are its own, a secure field's
  `password`, #4508), the later of overlapping siblings on top. It answers
  `{hit, window, key, node, seq}`, the node without its children, or `hit: false` with nulls.
- An action is never sent twice. A `ping` on the kept connection goes first: when it fails (the
  reader went away), the action was never written and is sent on a new connection. Once the action
  is written, every failure, a closed connection included, is the call's and is never retried,
  because the reader may have performed it before it closed (another client's `observe_stop`, a
  restart, a crash before its answer). That error has the code `ambiguous` (`ambiguous: the action may or may not have run: ...`):
  observe the screen before sending it again.
- iOS (#2429): see [Actions on iOS](#actions-on-ios).
- The CLI: `simee act <device> <window> <key> <action> [--text T] [--args JSON] [--expect JSON]`, `simee
  global-action <device> <action>`, `simee hit-test <device> <x> <y> [--display N] [--json]`.
  `act` and `global-action` print the method's answer as one JSON line. `hit-test` prints text: the
  window, the node's key and role, its `label`, `value` and `id` when it has them, and its `bounds`
  (`no node at (x, y)` when nothing is there); `--json` prints the answer as one JSON line.

### Actions on iOS

iOS's `act` (#2429) runs in the device's accessibility helper (`axserver`, the one `observe` keeps),
with simee's HID input where UIKit has no accessibility action. Each call reads the screen first, finds
the node by window `id` and `key` exactly as that read's frame keys it, checks `expect`, and performs
the action on the node's AX element from that same read, so nothing is acted on that the read didn't
show; a window or key that is gone is `stale`. The names are Android's where iOS has the same action
(`sim_a11y::ios_act`), and the numbers are UIKit's (UIAccessibility's
`_iosAccessibilityPerformAction:withValue:fencePort:`, read from iOS 26.5 and checked on 26.5 and 27.2):

| `action` | What runs |
| --- | --- |
| `click` | `accessibilityActivate` (2010), on the control that owns the node (see below). When the app refuses it (some table rows answer -25200), a tap on the node, as XCUITest's `tap()` does (see below) |
| `long_click`, `press_and_hold {duration_ms?, exact?}` | A press held on the node (or its owner) through HID (1000 ms by default, at most 10000): UIKit has no accessibility long press |
| `increment`, `decrement` | 2004, 2005 (a slider, a stepper, anything adjustable) |
| `show_on_screen` | Scroll to visible (2003); an element already on screen may answer `accepted: false` |
| `scroll_forward`, `scroll_down`, `page_down` / `scroll_backward`, `scroll_up`, `page_up` / `scroll_right`, `page_right` / `scroll_left`, `page_left` | A page of a scroll view or list (2006 / 2007 / 2008 / 2009): forward moves the content toward its end |
| `dismiss` | Escape (2013): closes a menu, sheet or popover |
| `focus` | Native focus (2044); a tap on the node when refused, as for `click` |
| `custom:<name>` | The element's custom action by name (attribute 2036, performed by its identifier with 2021). A name the element gives as `Name:Edit mode\nTarget:0x0\nSelector:(null)` is `Edit mode`. The answer lists `custom_actions`, the names the element has, and `offered: false` when none matches |
| `activate_link {text?, occurrence?}` | The node itself when it is a link; else the `occurrence`-th link (from 0, in reading order) under it whose label is `text`, case ignored (a WebKit `<a>` and the link inside it count once), activated with 2010. The answer's `link` names it; no match answers `accepted: false, offered: false` |
| `set_text`, `append_text`, `clear_text` | Text edits through HID (#2434) |

A `click` or a press held on a node that does nothing when pressed goes to the control that owns it
(#4452, `sim_a11y::ios_owner`, AutoMobile's `tapOn` promotion): the nearest ancestor that lists `click`
or is a button, link, switch, checkbox, radio or tab, else the switch, checkbox, radio or slider the node
labels (AutoMobile gives an unlabeled one the text drawn right before it, so a press on `Airplane Mode`
reaches its switch). The answer's `promoted_to` says where it went (`{key, role, label, why}`, `why` being
`ancestor` or `label`) and is absent when the named node was pressed. `expect` is still checked on the
node named. `args: {exact: true}` on `click`, `long_click` or `press_and_hold` acts on the named node itself,
as before. Nothing around a node that does something leaves it as it is. The other actions never move.

The answer is Android's `{accepted, offered, window, key, action}` plus `via` (`ax` or `hid`),
`ax_error` (the action's AX error; 0 when accepted) and `backend_used` (`native`; simctl has no element
actions, so `backend: stock` answers `unsupported`). `accepted` is the app's answer to the action, not
proof the screen changed: observe after it.

simee's presses land only where the node is what a finger touches (`sim_a11y::ios_act::press_point`):
the node's accessibility activation point when the app gives one other than its center (attribute
2007: a control in the corner of a larger element, as a widget's), else the node's center, else the point of its visible part nearest the center, where in the same read no
window above the node's draws (the keyboard's keys, an alert, which blocks everything it spans) and
no later overlapping element of its own window does (a tab bar, a toolbar, a sheet). Over an app's
node, SpringBoard's windows count as above it wherever they draw (the status bar, the Dynamic Island,
a banner), and Control Center, Notification Center and the lock screen, while they are open, block the whole screen as an alert does. Elements whose box spans their whole window are UIKit's containers and
cover nothing, except a sheet's or popover's dimming view (`UIDimmingView`, `_UIPopoverDimmingView`),
where a touch dismisses the sheet. The same element read twice covers nothing either: with
automation mode off, iOS 27.2's Settings lists each row both in its list's scroll view and again in
the list, with the same role, label, identifier, box and traits, and the later copy is not a cover of
the earlier one where it matches it element for element, down to the element at the point: a copy that holds
something the original doesn't, or stops above it, still covers (#3447). A node's visible part is its box
clipped to the scroll views and lists that hold it: a row scrolled wholly out of its list (iOS still lists
it where it would be drawn, over what is above the list) covers nothing and is never pressed (#4190). Points are in the display's pixels as the interface is turned (a
landscape iPhone's 2622x1206), the space of the helper's boxes and of `tap`. A node drawn by another
process inside the window (a remote view: the share sheet's items, whose boxes the helper reads in
the sheet's own space) is never pressed. Overlap within a window is judged by sibling order, later
on top, which a table's pinned section header can break, and the read is a few milliseconds old when
the press lands. A node with no such point gets no press: a long press is refused with an error
naming what covers it (its window, role, label and key), saying it is off screen (`show_on_screen` or
scroll first) or that a remote view draws it, and nothing is sent.

The tap after a refused `click` or `focus` is a second attempt, so `via: hid` means two: the AX
action that answered a failure, then the tap. An action can run and still answer a failure (a web
field takes focus and answers -25200), so the tap needs a read after the refusal in which the node is
still there and unchanged (label, value, checked, selected, focused, enabled, and its window's
element count); a node that changed or went away, or one covered as above, is not tapped, and the
answer is the AX one (`accepted: false, via: ax`) with `no_tap` saying why. With VoiceOver on, one tap
only selects, so the second attempt is VoiceOver's own (#6046): a tap puts its focus on the node, and once a
read shows it there a double tap lands on the same point (`gesture: double_tap`, and a `note`). Each
read right before a touch must show the node as the refusal left it (role, label, value, states, box, its
window's element count) with nothing over the point. When it doesn't, the focus goes to another node,
or VoiceOver was started some other way before iOS 27.2 and leaves touches to the app, no double tap is
sent: `accepted: false` and `no_tap`. Once the first tap was sent, a focus that never moved or a
screen that changed without the double tap is `ambiguous`: VoiceOver may have left that tap to the
app. So are two taps too far apart for one double tap. A long press with VoiceOver on is the same with the second tap held
(`gesture: double_tap_hold`, #6066), VoiceOver's own way to pass a press on, 1 s longer than asked, since VoiceOver keeps the
first part; where it can't be sent, `accepted: false` and `no_tap`. `may_have_run: true` beside `no_tap` says that the node
changed after the refusal, or couldn't be read, so the refused action may have run all the same. A change in the moment
between the last read and the double tap can still misplace the press, as it can any tap. The read after the
refusal says whether VoiceOver is switched on, so with it off nothing more is asked. An action is sent once:
a failure after it was sent is `ambiguous`, including a HID press that fails once started. Only the
numbers above are ever sent, and the helper itself refuses any other number from any client: others
can crash the app that receives them (2014, scroll to a point, aborts SpringBoard when its value
isn't a point). The numbers were read from iOS 26.5 and checked on 26.5 and 27.2, and on
watchOS 27.2, so the actions they carry answer `unsupported` on any other runtime (`long_click` and
`press_and_hold`, simee's input, still run there). On an Apple TV and a Vision Pro every node action
answers `unsupported`: tvOS 26.5's apps refuse activate and escape and take no touches (use
`focus_navigate` with `select`), and visionOS 27.2's refuse activate, where a node's box isn't in the screen's
space to press either.

`global_action` on iOS goes through simee's input (`via: hid`), since the App Switcher, Notification
Center and Control Center have no accessibility call a simulator process may make
(AXSpringBoardServer's `openAppSwitcher`, `showNotificationCenter` and `showControlCenter:` do nothing
from one):

| `action` | What runs |
| --- | --- |
| `home` | The Home button (every Apple device that has one) |
| `recents` | The Home button twice, as AutoMobile opens the App Switcher on a simulator; nothing when it is already up. The answer's `showing` says whether the switcher came up within 4 s, with a `warning` when it didn't (no app open, or the press wasn't taken) |
| `notifications` | A swipe down from the top edge, left of the middle; nothing when it is already up, and once more when it isn't up 2 s later. `showing` says whether it came up, with a `warning` when it didn't (the device is locked, or something took the swipe) |
| `quick_settings` | A swipe down from the top right corner; up from the bottom edge on an iPhone with a Home button. Checked and tried again as `notifications` is |

The last three run on an iPhone or iPad. iOS has no `back` or other global action: those answer
`unsupported`. `accepted` means the input was delivered.

## The stock path (Android)

`observe` and `act` with `backend: stock` (#2432) use only the stock tools: one `adb exec-out` of
`cat /proc/uptime; wm size; wm density; uiautomator dump /dev/tty`, then the device's API level and, on API 30
and later, `dumpsys window displays` cut by `grep` to the lines the insets read (#4568; the same call, no
second adb round trip: a read that has no such dump is a read as before) (an uncompressed dump, so the
views accessibility ignores are in it, as the reader reads them), converted on the host
(`sim_a11y::uiautomator_wire`), and `input` for actions. A dump takes about 2 s (half of
it `uiautomator` starting, half the wait for a still screen and the read); the reader's read is one round trip. `uiautomator` waits up to 10 s for the screen to be
still and simee tries three times, so a screen that keeps moving fails after about 34 s.
`stock_timeout_ms` on `observe` bounds that, all tries together (#4913): the device's own `timeout`
ends the dump, and the error says the limit was reached. Under 2 to 3 s even a still screen may not be read. The frame has the shape above; what a dump can't
give is left out or null, never filled in:

| Field | Stock |
| --- | --- |
| `source` | `uiautomator` |
| `epoch`, `seq` | per host process: `seq` counts that process's stock reads |
| `read_ms` | the host's round trip of the read (a dump doesn't time itself) |
| `device_uptime_ms` | `/proc/uptime` before the dump |
| `displays` | one, `wm size` (override first, turned with `rotation`) and `wm density` over 160; `rotation` from the dump; `insets` from `dumpsys window displays` as the native reader's, on API 30 and later and when that dump came whole and describes the frame's screen ([Display geometry](#display-geometry-android)), else none (#4568) |
| `keyboard`, `automation`, `errors` | left out: a dump has none of the keyboard's keys (`keyboard`'s stock path reads `dumpsys input_method`); where the keyboard is, `windows` says |
| `focus` | the first node the dump marks `focused` |
| `windows` | the dump's windows: on API 36 the active window only (no status bar or navigation bar). First, while the software keyboard is up, a `keyboard` window (#4502): its box from the visible `ime` source of the same `dumpsys window displays` as `insets` (API 30 and later, and only when that dump came whole and describes the frame's screen), `root`, `app` and `title` null. A floating keyboard takes no room from the app, so its `ime` source is empty: its box is then the one around the touchable region of its window in `dumpsys window InputMethod` (#4735), which is the box the native reader gives it |
| window `id` | FNV-1a of `<display>/<package>/<root class>` in 31 bits (the next free id on a clash), the same read to read while that window shows |
| window `kind` | `alert` by the dialog rule in [Windows](#windows), `system` for `com.android.systemui` and its `com.android.systemui.*` siblings (#4503), else `app`; `keyboard` for the window manager's keyboard above; never `overlay` |
| window `layer`, `active`, `focused` | `layer` counts down from the first window listed; `active` and `focused` are the window holding the focused node, else the first app window |
| window `pid`, `title`, `pip` | null, null, false |
| node `key` | the path form `p0.1.2` (a dump has no source node id): it names a position, so a row inserted above changes the keys after it |
| node `heading` | left out: a dump has no heading flag |
| node `value` | a text field's text; null elsewhere (no state description) |
| node `hint` | API 34 and later only |
| node `actions` | what `input` performs here, from the dump's flags: `focus` (focusable, not focused), `click`, `long_click`, `scroll_forward` and `scroll_backward` (scrollable), `set_text` (an enabled text field) |
| `native` | `flags` (`clickable`, `long_clickable`, `focusable`, `focused`, `scrollable`, `checkable`, `checked`, `selected`, `enabled`, `password`, and `visible_to_user` for a node with a box on the screen: a dump also lists rows scrolled out of a list, with an empty box), `text`, `desc`, `class`, `resource-id`, `package`, `drawing-order` (API 34+). None of `links`, `web_role`, `url` (a dump has no node extras, so a web link reads `group`), `state_description`, `error`, `pane_title`, `tooltip`, `unique_id`, `range`, `collection`, `collection_item`, `input_type`, `live_region` or `max_text_length` |

`act {window, key, action, args?, expect?, backend: "stock"}` reads the screen the same way, finds
the window by its stock id and the node by its key, checks `expect`, and runs `input` at the part
of the node inside its window, off any app or dialog window drawn over its own (`sim_a11y::android_press`, #4460, AutoMobile's rule: only the nodes of such a window cover, so its empty part, the status bar, the navigation bars and `overlay` windows let a tap through; the center of the visible part, else of the largest clear piece; a node with nothing clear answers an error naming the window over its center (not how much of the node it covers: the keyboard or another window may cover the rest) and sends nothing; a scroll swipes inside that clear part, not the node's whole box; a point under a visible status bar or three-button navigation bar moves into the part of the node the bar leaves, and a node wholly under one is refused naming the bar, as AutoMobile's does, but only on a display with `insets`, which a stock frame has on API 30 and later when its window manager dump came whole (#4568; [Display geometry](#display-geometry-android)); `plan_run`'s element taps use it too). The keyboard's window is cut out the same way, from a stock frame on API 30 and later too (#4502): a node half under the keyboard is tapped above it, and one wholly under it is refused. While a modal dialog is up Android lists only the dialog's window, so a node under it is not in the frame: its selector answers "no element matches" and the cover can't be named (#4527). `click` and `focus` tap that point, `long_click` holds it 1 s
(`input swipe` in place), `scroll_forward` and `scroll_backward` swipe across the middle half of it
(across its width for a `Horizontal*` or `ViewPager` class, else its height), `set_text` and
`clear_text` tap it, press `KEYCODE_MOVE_END` and one `KEYCODE_DEL` per character it holds (none for a field showing its hint; a multi-line field adds as many `KEYCODE_FORWARD_DEL`), then
type with `input text` (printable ASCII; `%s` is cut so it isn't typed as a space). Other actions
answer `unsupported` before anything runs. The answer adds `via: "input"`, and `accepted` means
the input was delivered: the stock tools can't say whether the app took it. The lines run on the
shell's input, not the host's command line, and a failure once they were sent is `ambiguous`. A
key from a native frame names nothing in a stock read (and the other way round): observe with the
same backend first. `auto` acts through `input` only when the reader couldn't start on the device,
since nothing was sent.

UiAutomation has one connection. While simee's reader holds it (after a native `observe` or
`watch`, until `observe_stop`), the system kills a dump. So simee's own callers share it (#2114):
`a11y_tree`, `a11y_element`, `a11y_audit` and `biometric {action: "enroll"}` read the screen
through the reader (one observe frame as the dump's tree, `source: "uiautomation"`, keeping the
nodes AutoMobile keeps: [The tree read through the reader](#the-tree-read-through-the-reader)), and
the stock path, whose frames and keys are uiautomator's, hands the connection
over: `observe`, `act` and `system_alert` with `backend: "stock"` stop the reader, run the dump
(and `act`'s input), and start the reader again. A watch feed in the same process (`simee serve`, `simee mcp`) waits out
the hand-off and answers its next poll with `reset: true` and the restarted reader's frame, then
streams diffs as before; a feed in another process ends, as at an `observe_stop`. A hand-off costs
the reader's restart, about 1 to 2 s on top of the dump.

`a11y_tree`, `a11y_element` and `a11y_audit` take `backend` too. By default (`auto`, native first)
they read through the reader whether or not one runs: with none, they start one, read, and stop it,
so `uiautomator` and instrumentation can connect afterwards; one that ran is left running. An
`observe` or a new `watch` in the same process waits for such a read; one in another process that
connects during it loses its connection when the reader stops (`observe` starts another). When the
reader can't be started or read, `auto` dumps and says why (`fallback_reason`); a test that holds
UiAutomation is left alone, and both reads then fail and name it. `stock` is the dump, with the
hand-off above. The reader reads at once, where the dump first waits for the screen to be still: call
`wait_idle` before a read that must not catch an animation halfway.

Until simee 0.7.0 `auto` dumped unless a reader ran. The two trees differ (below), so element ids
from a dump don't fit the reader's tree, and an `a11y_audit` baseline recorded from a dump may
report new findings: record it again, or audit with `backend: "stock"`.

### The tree read through the reader

Owner decision (#2114): the tree read through the reader keeps what AutoMobile's CtrlProxy keeps,
so it isn't the dump's. The rules are AutoMobile's `extractFromAllWindows`
(`ondevice/android/control-proxy/src/main/kotlin/dev/jasonpearson/automobile/ctrlproxy/ViewHierarchyExtractor.kt`
and `OcclusionCalculator.kt`, with `HierarchyController.kt`'s defaults: no text filter, occlusion on,
`disableAllFiltering` off), applied by `sim_a11y::automobile` to the frame's nodes, in this order:

1. Windows: every window on the display that has a root (status bar, navigation bar, keyboard and
   overlays too, not just the active one a dump reads); on display 0, while one of its windows is
   focused or active, the keyboard and SystemUI windows of other displays as well.
2. Per window, extraction (`extractNodeInfo`): a node wholly outside the display's real size goes
   with its subtree; a zero-area node goes unless a child stays; a node with no children goes unless
   it meets AutoMobile's criteria (`meetsFilterCriteria`): a non-blank text, description, resource
   id, unique id, state description, error, hint, tooltip or pane title; one of the flags
   `clickable`, `scrollable`, `focusable`, `focused`, `checkable`, `checked`, `selected`,
   `long_clickable`; or `heading`, a live region, collection, collection item or range info, an
   input type AutoMobile names, an action it names other than the baseline four (`select`,
   `clear_selection`, `accessibility_focus`, `clear_accessibility_focus`), `accessibility_focused`,
   or extras (the `extras` flag). Only the first 256 children of a node are read. Nothing is dropped
   for `visible_to_user` (AutoMobile calls it unreliable) or for not being important for
   accessibility (it reads with `flagIncludeNotImportantViews`, as the reader does).
3. Per window, wrapper pruning (`optimizeWindowRoot`): a node that meets no criterion and isn't
   clickable, focusable, selected or long-clickable gives way to its children, and goes when it has
   none. The window root stays from API 30 (`BaselineWrapperPruning.kt`); below API 30 it is pruned
   like any node and the baseline actions and a node's extras count as criteria.
4. Across windows, occlusion (with two or more windows left): nodes are ordered by window layer,
   then pre-order index; a node other than a window root goes, with its subtree, when the nodes
   after it in other windows, each clipped to its window's bounds, cover 95% or more of it. A
   keyboard window never covers another window's nodes; nodes of one window never cover each other.
5. The window roots go under the `application` root bottom window first (layer, then id); the root's
   `package` is AutoMobile's primary window's (`pickPrimaryAppWindowId`: the focused application
   window, or with the keyboard focused the active or topmost one; else the active window).

One read visits at most 10 000 nodes, none deeper than 100 below its window root, and at most 256
children of a node (`HierarchySnapshotOptions`' defaults and `MAX_CHILDREN`). The node budget is
shared across the windows in the order the framework lists them, each window not yet read keeping
`10000 / (2 x slots)` nodes for itself (`HierarchySnapshotBudget`, with AutoMobile's extra slot for
the active window's fallback read). A read that stopped short says why in the root's
`native.truncation` (`max_children`, `max_depth`, `max_nodes`, and from the reader `root_timeout`, `read_busy` and `window_list_timeout`).

The reader (`SimeeUi.java`) enforces the same limits while it reads (#4463), so what it sends is
already within them: it stops at depth 100, 10 000 nodes shared by the windows of a display with the
same reservations (each display has its own budget; `SimeeUi.Budget` is
`sim_a11y::automobile::Budget`'s arithmetic) and 256 children. The walk below a window's root has
no time limit. What is bounded, as in AutoMobile's `WindowReadGuard`, is the call for a window's
root and the call for the window list, each 1 500 ms on a worker, with a window that missed it left
alone for 5 s and until its worker is done. A window whose root missed it is in the frame without a
tree and with the reason `root_timeout` (in its `truncation` and as its `incomplete`, not `null_root`:
the framework didn't answer, it didn't say there was no root); a read the pool couldn't start (all
8 workers are stuck in calls that never returned) says `read_busy` the same way, as it isn't a
timeout; a window list that missed it falls back to the active window, which carries
`window_list_timeout`. Each window's own `truncation` says which limits cut
it, and the tree's `native.truncation` is their union with the host's budget's.

Each window root's `native` says its window's `window_kind` (`app`, `keyboard`, `system`, `alert`,
`status_bar`, `overlay`) and, when the root has none, carries its window's app as `package`, also
when pruning below API 30 put the window's nodes under one bare wrapper or let the root give way to
its child.

simee's own rules, past AutoMobile's:

- Each window's tree is clipped to its window's bounds after occlusion: a box becomes its part
  inside the window, and a node wholly outside goes unless a child stays (the window root always
  stays). AutoMobile doesn't clip. Gboard's window root overstates its window (on API 36 it spans
  y 48 to 1280 for a keyboard window at y 674 to 1280), and unclipped it would answer
  `a11y_element` for nearly every pixel of the app under it.
- `a11y_element` answers with the topmost window at the pixel (the last root child whose clipped box
  holds it), so the keyboard answers only over the keys.
- `a11y_audit` leaves the keyboard's window out, as AutoMobile's audit leaves out input-method nodes
  (`WcagAudit.ts`, `isInputMethodElement`); `include_keyboard: true` audits it too. The status bar
  and navigation bar are audited, as AutoMobile audits them, so a server-read audit can find more
  than a dump's, which reads only the active window.
  Contrast is read from the screenshot, so text that the keyboard or another window covers, even in part, is counted in
  `not_evaluated` and not judged (`ContrastCoverage.ts`).
- `biometric enroll` reads Settings' windows when it has one on screen, else every window but the
  keyboard's, so a keyboard key or a status bar text isn't taken for Settings' button (AutoMobile's
  lookups prefer the active window first, and leave keyboard keys out of a text match).
- A UI server another simee build started (another source version) isn't read: an older one sends
  no `extras` flag, so nodes kept only for their extras would go without a word. The read is
  refused and names `observe_stop`; the next `observe` starts the current server.

What simee's reader can't give AutoMobile's rules: a node's extras are one flag (so below API 30 an all-false androidx bitmask doesn't keep a node as it
would there), and inverted bounds read as zero-area rather than off-screen. Where the port differs
otherwise:

- The primary window counts an `alert` window as an application window. The reader turns a
  `TYPE_SYSTEM` window holding `android:id/button1` or `alertTitle` into `alert`, so a focused or
  topmost system dialog of that shape becomes the primary window, where AutoMobile answers no
  primary window and takes the active window.
- The root's `package` falls back only to windows whose tree survived extraction. AutoMobile takes
  the primary or active window's root package even when its processed tree is empty, and then
  recovers the active window's tree through `rootInActiveWindow`, which simee doesn't read.
- The other displays' keyboard and SystemUI windows join display 0 on every API level. Below API 30
  AutoMobile reads `service.windows`, the default display only.

On Settings' home screen on API 36 this keeps about as many nodes as AutoMobile's capture and more
than a dump, which leaves out the system windows and lists only the views important for
accessibility.

### AutoMobile's view (Android)

`observe` and `watch` answer the frame as the reader read it: every window of every display, topmost
first, nothing pruned. `view: automobile` (#4462; `raw`, the default, is the frame as read) answers
the tree AutoMobile's CtrlProxy would for one display, in the same v1 frame, so a receiver, `act`
and `hit_test`'s keys work on it as on any frame. The default stays `raw`: callers that read every window (the
keyboard, a status bar, another display's) and `act` on what they see rely on it, and a view changes
which nodes, windows and window order they get. It is a parameter, not the default, until that is decided.

What it does, with the rules of [The tree read through the reader](#the-tree-read-through-the-reader)
(`sim_a11y::observe_view`, over `sim_a11y::automobile`):

- `display` (`active` by default, [below](#one-display-android)): AutoMobile's `windowsForDisplay`: the windows on
  that display and, on display 0 while one of its windows is focused or active, the keyboard and
  SystemUI windows of the other displays. `displays` lists the ones the windows are on and `display`.
- Per window: extraction, wrapper pruning and the node and depth budget, as [there](#the-tree-read-through-the-reader).
  A window whose tree comes to nothing is left out, as AutoMobile leaves it. With more than one window,
  occlusion: a node 95% covered by later windows' nodes goes with its subtree; **a node covered in part
  says so** in `native`: `occlusion_state: "partial"`, `occluded_by` (the label of the node that covers
  most of it: its resource id, else description, else text, else a class that isn't a generic one, else
  `unlabeled view`) and `occluded_by_key: {window, node}`. A window root that is 95% covered stays and says
  `occlusion_state: "hidden"`. The marks are AutoMobile's `occlusionState`, `occludedBy` and
  `occludedByViewId`, checked against its API 30 to 36 captures.
- Nothing is clipped (`a11y_tree` clips to each window; AutoMobile doesn't), and the reader's `key`s are
  kept, with `id` and `order` numbered anew in each window. A node the rules make (below API 30 the pruned
  roots can leave several nodes at the top, which go under one bare node) has the key `am:root`.
- Windows are selected as AutoMobile's `windowsForDisplay` does (the display's own in the reader's order, then, on display 0,
  the keyboard and SystemUI windows of every display by display id, each id once), and go **bottom first**, by `layer` then `id`: AutoMobile's
  order, the reverse of the reader's.
  `view.name` says which order a frame has.
- `view`, `primary_window`, `a11y_focus`, `keyboard`, `foreground_activity` and `screen_identity` are of the view's windows. `focus` is
  null when the node it named was pruned or covered. `truncation` says when the budget stopped the read or the reader cut part of a window out (its windows' `truncation`, as `a11y_tree`'s).
- **A window with no root stays**, saying why in its own `incomplete` (the reader's `null_root`,
  `read_failed`, `root_timeout` or `read_busy`), and the frame says what is short in its `incomplete` (#4468), AutoMobile's
  `ctrlProxyIncompleteReason` in its precedence: `active_window_null_root` (the active window has no
  root), `app_window_null_root` (the primary window has none), `no_app_window_root` (no application
  window has a root and SystemUI isn't in front). AutoMobile's `window_read_skipped` and
  `window_list_skipped` are its extractor's own timeouts; the reader's are `root_timeout`, `read_busy` and
  `window_list_timeout`, in the `truncation` of the window and the frame, not in the frame's `incomplete`.
  These reasons are those of the CtrlProxy source simee imports (`ondevice/android/control-proxy`).

`watch` with a view is a feed of its own (one per device and display; `observe_stop` ends them all, and `stop` with a
feed's cursor ends it whatever `view` the call names): the feed reads the reader's frames, takes the
view of each and diffs the view before against the view after (`Frame::diff`), so each diff leads
from the frame the caller holds to the next. A change of the reader the view doesn't show (a wrapper
the rules prune moved, a hidden node changed) is no change of the view: it is carried, with the next answer, as one diff with no changes that moves the caller to the
reader's newer `seq` (so a gesture's `frame` names a read the reader still vouches for), and the next diff's `base_seq` is the
last read sent. Pass the same `view` and `display` with every poll: a cursor
of another view's feed resets to this one's.

### One display (Android)

`display` (#4476) picks the display a call reads, as AutoMobile's capture does (`ViewHierarchyExtractor.selectDisplayWindows`,
`targetDisplayId`; its `display` parameter is `active`, `all` or a panel). It is an id from `displays`, or:

- `active`: AutoMobile's `targetDisplayId`, taken at each read: display 0 while one of its windows is focused
  or active, else the first display (by id) with a focused window, else the first with an active one, else 0.
- `all`: every display, which is the frame as the reader read it.

**Which windows a display takes** (`sim_a11y::automobile::windows_for_display`, AutoMobile's `windowsForDisplay`): every
window on the display, and, for display 0 while one of its windows is focused or active, the keyboard
(`kind: keyboard`) and SystemUI (`app: com.android.systemui`) windows of the other displays, each window once. Any other
display takes only its own. This is the rule `view: automobile` has always used for its windows; `display`
without a view applies the same rule to the reader's frame.

- Without `view` (or `view: raw`), `display` cuts the frame to those windows, as the reader read them (nodes unpruned, topmost
  first, the reader's order). The frame says `view: {name: "raw", display, api: null}`, and `displays`, `focus`,
  `a11y_focus`, `primary_window`, `keyboard`, `foreground_activity` and `screen_identity` are those of the windows left (`primary_window`
  is the display's: AutoMobile's pick among them).
- With `view: automobile`, `display` is the display of the tree, `active` when left out (this was display 0; the two
  differ only while display 0 has no focused or active window and another display has). The
  view's rules (one primary window, one occlusion scope, one node budget) are a display's, so `all` (#4552, `observe` only) answers
  the `active` display's frame with `other_displays`: a whole frame for each other display in `displays`, by id, all from the
  same read. AutoMobile's `display: "all"` lists physical panels only; this has every display with a window. `watch` and `scope` take one display, and
  `supplement` fills the `active` display's frame only.
- Without `display`, `observe` and `watch` read every display as they did before the parameter: callers that name none
  (`act`, `tap`, `plan_run`, `screen_compare`, recordings, the desktop) are unchanged. A display the frame has no window on
  is a bad parameter, not an empty frame.
- `watch` honors it: a feed is one view and display (`stop` and `observe_stop` name the device, as for a view), and
  a change in a window the display doesn't read is no diff. A feed of `active` whose display moved (a window on another
  display took focus) answers `reset: true` with the frame of the new display, since `view.display` isn't a diff's to change.
- iOS has one display here: `display` is refused there.

A frame that is already a view is refused; a `display` the frame has no window on is a bad parameter.

### AutoMobile's view (iOS)

`view: automobile` on iOS (#5457) answers AutoMobile's iOS hierarchy from the same read (`sim_a11y::ios_automobile`), in the
same v1 frame. `raw` stays the default. Each node is the reader's, `key` and fields kept, with two members added:

- `$`: AutoMobile's attributes of the node, as its `ViewHierarchyResult` has them: `text`, `value`, `resource-id`, `class`, `role`,
  `bounds` (`{left, top, right, bottom}` in whole points), `hint-text`, `view-id`, `actions` and the booleans as strings. What each comes
  from, and what is never there, is in [automobile-observe.md "Field mapping"](automobile-observe.md#field-mapping).
- `extras`: `automobile:iosWindowLayer`, how far the node's window is from the front (`"0"` the topmost), on a window's top nodes
  when two or more windows have any.

```json
{"key": "...", "role": "button", "label": "General", "bounds": {"x": 48, "y": 823, "width": 1110, "height": 156},
 "$": {"text": "General", "resource-id": "com.apple.settings.general", "view-id": "com.apple.settings.general", "class": "UIButton",
       "role": "button", "clickable": "true", "bounds": {"left": 16, "top": 274, "right": 386, "bottom": 326}}, "children": []}
```

AutoMobile's tree is one application node over what the windows hold, in order, with `children` as `node`. A window's `root` has no
`$` when AutoMobile's tree has the window's nodes in its place, and has one when AutoMobile keeps the window (it has an identifier);
a kept window with an alert is beside it under a bare root, `am:root`. With `jq`:

```bash
simee observe <udid> --view automobile | jq 'def am: {"$"} + (if .extras then {extras} else {} end)
  + (if .children == [] then {} else {node: (.children | map(am))} end); [.windows[].root | if has("$") then . else .children[] end | am]'
```

- **Windows** are those AutoMobile's runner reads: the app in front's and its keyboard, then an alert SpringBoard shows over it
  (that alert only), back to front; SpringBoard's own when no app is in front. A view service's window is left out: the app that hosts it
  has the same nodes. `primary_window` is the app in front, AutoMobile's `packageName`.
- **Pruning** is the runner's and its converter's: elements over 50 points off the screen, empty ones, and copies of another
  (`native.duplicate_of`) go; a `UIView`, `UIWindow` or `UIImageView` that says nothing gives way to its children; a label that repeats
  its control's text, a repeated scroll bar or dictation key, and an icon's artwork go. An app's alert or sheet comes after the
  window's other nodes.
- `focus` is null when its node went. `keyboard`, `screen_identity`, `errors` and the rest are the read's.
- `$` and `extras` aren't in a window's hash, which a receiver can check as before; a diff carries a node whose `$` changed. `watch`
  with the view is a feed of its own, as on Android.

### The frame's own fields (Android)

Three fields of the envelope say what the screen is showing, all derived on the host from what the reader
sent (`wire::Frame::refresh_derived`), so they are in every Android frame, a stock one too, and in the diff
that changes them:

- `primary_window` (#4469): AutoMobile's `pickPrimaryAppWindowId` over the display's windows (display 0 in a
  frame as read, a view's display in a view): the focused application window (the topmost when several);
  with the keyboard up or no window focused, the active application window that has a root, else the topmost; none
  when another kind of window has focus, then the active window. An `alert` counts as an application window. Its
  `app` is the package AutoMobile calls `packageName`: with the keyboard focused it is still the app under the
  keyboard's, where the focused window's `app`, which a converter would take, is the keyboard's.
- `foreground_activity`: `<package>/<class>` as AutoMobile writes `foregroundActivity`, from the reader's
  `window_state`, the last `TYPE_WINDOW_STATE_CHANGED` event (the reader keeps it whether or not anyone
  watches): the class cut to what follows the package when it starts with it
  (`com.example/.MainActivity`); null when the event came from another package than the primary window's
  (an overlay), when its class is a framework view's (`android.widget.*`, `android.view.*`, a `DecorView`), or
  when the reader hasn't seen an event since it started. It follows activity changes, not what a screen shows: for
  the activity in front now, whatever the reader has seen, `foreground` reads the system.
- `a11y_focus`: the first node, windows in order, that lists `accessibility_focused` in `native.flags` (the
  system has one): `{window, node}`, or null. The reader's diffs don't carry it: the host recomputes it after each
  and says it in the diff, so a diff that removes the node it named (TalkBack's focus leaving with its screen)
  applies, and the diff says `a11y_focus: null`.

### Hidden regions (Android)

`hidden_regions` (#4474) names the parts of a Compose screen whose content accessibility likely can't see, such as an
`AndroidView` that hides its descendants (`no-hide-descendants`) or draws its own content. An element that isn't found
may be in one. It is AutoMobile's `contentHiddenRegions`, worked out on the host from the nodes already read
(`sim_a11y::hidden_regions`):

```json
"hidden_regions": [{"window": 1, "bounds": {"x": 0, "y": 478, "width": 1080, "height": 1672},
                    "reason": "compose-interop-no-hide-descendants", "area_percent": 68}]
```

- A region is the outermost node under a Compose host (a class containing `ComposeView`) that has no text or
  description, can't be clicked, long-clicked or scrolled, and has at most 25% of its box under direct children that show
  something.
- `bounds` is that node's box inside its host, its window and its display. `area_percent` is its share of that display,
  rounded down. A region of 25% or less isn't reported.
- It is a guess from the shape of the tree. A nearly empty page (Contacts with only "No contacts yet") is reported too,
  as AutoMobile reports it. A region under a dialog or the keyboard is still reported.
- `reason` is always `compose-interop-no-hide-descendants`.
- `observe` and `watch` say the same: a diff carries the whole list when it changed, `[]` when there is none now.
- `view: automobile` and `display` keep the regions of the windows they read, taken from the nodes before pruning, since
  pruning drops the Compose hosts. `scope` keeps those of the windows it leaves.
- The stock path applies the rule to the dump's nodes, so only to the windows a dump lists.
- `tap`, `type` and `drag_and_drop` by selector name the regions in their error when nothing matches.
- iOS frames have none.

One difference from AutoMobile: from API 30 its extractor drops an empty node that says nothing before it looks for
regions. simee reports such a node when it is large enough, since a view that hides everything can look like that.

### Naming the screen (Android)

`sim_a11y::screen::name` and `name_frame` (#4475) name a screen from the first of these that has one, with the
confidence the name carries (all but `sdk_route` are `inferred`: none of those is the app's own route):

| Tier (`source`) | Confidence | What it is |
| --- | --- | --- |
| `user` | 1.0 | The user's rename. |
| `sdk_route` | 0.98 | The route the app's AutoMobile SDK last reported, when the frame's `screen_identity` is the SDK's (#4553; `name_frame` and `explore`'s graph, not `name`, which has only a tree). |
| `pane_title` | 0.95 | `native.pane_title` of the foreground app window ([`foreground_app_window`](#the-frames-own-fields-android): the primary window when it is an application window, else the focused, active or topmost application window of that app): the first non-blank one in document order, the keyboard's skipped. Apps set it (`setAccessibilityPaneTitle`, Compose `paneTitle`) to announce a screen or pane change; it is AutoMobile's `deriveAndroidScreenIdentity` second tier (`[package, paneTitle]`, medium confidence), after the SDK's route. A system window's (the status bar's "Status bar") never names the app's screen. |
| `title` | 0.9 | A heading or title bar's text outside scrolling containers. |
| `tab` | 0.6 | The selected tab's label. |
| `activity` | 0.4 | The foreground activity's class name. |

The same pane title is also the screen's **key** (`screen::identity`), as AutoMobile keys a screen
`[["package", p], ["paneTitle", t]]` (`AndroidScreenIdentity.ts`, medium confidence): it is part of the
fingerprint's hash, so one layout under two pane titles is two screens to `same_screen` and the `Detector`, and each
`Screen` keeps its `identity` (a `ScreenKey`: tier `pane_title`, else `fingerprint` at 0.5, the inferred hash: a navigation graph needs a key for
every screen). A tree with no pane title keeps the hash it had.

**On the frame** (#4558, #4569, #4596) the identity is `screen_identity`, AutoMobile's `screenIdentity` in snake case, on `observe` and `watch`
frames and diffs of both platforms. Android's (`view: raw`, `view: automobile`, a display's cut and the default view):

```json
"screen_identity": {"platform": "android", "source": "heuristic", "confidence": "medium",
                    "key": "[[\"package\",\"com.android.settings\"],[\"paneTitle\",\"Network & internet\"]]",
                    "components": {"bundle_id": "com.android.settings", "navigation_title": "Network & internet"}}
```

**The app's own route** (#4553; nothing connects an app's SDK yet: arming is #2479 and #2480): when the app in front embeds the AutoMobile SDK and is connected over the
[SDK channel](design/sdk-channel.md), `observe` answers what its last `navigation` event named, ahead of the tree, as AutoMobile does
(`deriveSdkNavigationScreenIdentity`): `source: sdk`, `confidence: high`, a `key` of the app, the route, the tab, the presentation and the
arguments, and `components.navigation_route`. It holds while the process that reported it is connected: an app that restarted has the tree's
identity until it reports again. An iOS alert or sheet stays the identity, as it is over whatever route the app is on. `watch` says the tree's
identity only: poll `sdk_events` with `kinds: ["navigation"]` for routes as they change.

`platform`, `source`, `confidence` and `components` are AutoMobile's (`heuristic`: read off the tree; `sdk`: the app's own route). `confidence` is its word, `high`, `medium` or `low`, not a number (an earlier build of this field said `0.7`
for `medium` and had a `tier`; neither was released). It is read from the frame's own tree, the first pane title in document order of the foreground
app window ([`foreground_app_window`](#the-frames-own-fields-android)) under the primary window's package, so observing costs no
read and no walk beyond one window's nodes. **Without a pane title it is `null`**, as AutoMobile returns none: the inferred
fingerprint is *not* a `screen_identity` (an earlier version of the library fell back to it at 0.5; a consumer that needs a key
for every screen keys by the fingerprint itself). A diff says `screen_identity` when it changed (null when it went). `a11y_tree`
doesn't carry it: AutoMobile's observe result does, and its view hierarchy (which `a11y_tree` corresponds to) doesn't.

**A stock `uiautomator` read can't know it.** A `uiautomator dump` carries no accessibility pane title (it is not one of the
attributes of a `<node>`), so the stock path's `screen_identity` is always `null`. There, `null` doesn't mean the app set no pane
title; it means the read can't see one. On the resident reader (`backend: native`, the default) `null` does mean the foreground
app window has none. A caller that must tell the two apart reads `source` on the frame (`uiautomator` for the stock read).

### Screen identity on iOS

iOS trees have no pane title. `screen_identity` there is AutoMobile's `deriveIosScreenIdentity`
(`src/features/observe/ios/IosScreenIdentity.ts`), a different derivation read off the tree the frame already has
(`sim_a11y::ios_identity`, #4569), with the same fields as Android's:

```json
"screen_identity": {"platform": "ios", "source": "heuristic", "confidence": "high",
                    "key": "[[\"bundle\",\"com.apple.Preferences\"],[\"nav\",\"Settings\"]]",
                    "components": {"bundle_id": "com.apple.Preferences", "navigation_title": "Settings"}}
```

| Signal (`components`) | Read from | Confidence |
| --- | --- | --- |
| `navigation_title` | the first label, static text or `_UINavigationBarTitleControl` under a navigation bar that has text, else the last bar's own label | `high` |
| `modal_class`, `modal_title` | the first alert (`UIAlertController`) or action sheet (`UIActionSheet`, only a node that says so itself: type 5; a real `UIAlertController` sheet reads as `UIAlertController`), with the first text at or under it | `high` |
| `presentation: "popover"`, `modal_title` | the node whose children include `PopoverDismissRegion`, with the first label among its other children | `high` |
| `selected_tab` | the first selected node with the `tab` role, a selected button inside a tab bar, or a selected item of the iPad's floating tab bar (`_UIFloatingTabBar`; its items are list items, element type 75, which AutoMobile's rule doesn't accept): its label, else its identifier. A selected list item elsewhere is no tab | `medium` |
| `focused_element_id` | the first focused node that has one: its identifier, else its label, else its class (AutoMobile's runner has a `view-id` step between the identifier and the label; it is its own generated id, which means nothing to a caller, so it is left out) | `medium` |
| `keyboard_visible` | the frame's own `keyboard.shown` | `medium` |

`high` is any of the first three; `medium` is any of the others without them; a frame whose only signal is a modal title is `low`
(AutoMobile's rule, which no read produces yet). `key` is the signals present as a JSON array of `[name, value]` pairs in the order
`bundle`, `nav`, `modalClass`, `modalTitle`, `presentation`, `tab`, `focus`, `keyboard` (AutoMobile's `makeKey`); `bundle_id` alone is not a
signal. **A frame with no signal is `null`**, never a guess.

- **The tree is the foreground app's, all of its windows**, as AutoMobile's runner snapshots the app: the windows (kinds `app` and
  `alert`) in the frame's order, an app's `alert` windows after its others (the app's own order: the runner takes alerts out of the
  tree and appends them last; the order among the other windows is the helper's, not checked against a runner on a device), with their alerts and action sheets taken out and appended after, then SpringBoard's alerts and
  sheets (the runner snapshots SpringBoard on each capture of another app, `ElementLocator+Snapshot.swift:107`), all under the app's
  bundle id. So an overlay window can't hide the title under it, and SpringBoard's location prompt over Maps reads
  `{bundle_id: "com.apple.Maps", modal_class: "UIAlertController", modal_title: "Allow “Maps” to use your location?"}`, `high`. An app's own
  alert is read whether it is the whole window (the window's kind is `alert`) or a second one. The app in front is the focused, else
  the active, else the topmost app or alert window of an app other than SpringBoard. When that app's read failed (an app just launched
  answers `AX 5` for its first seconds; the frame's `errors` name it) and no app window was read, the app is still the one in front,
  as `foreground` says: a permission prompt over it is keyed to it, not to SpringBoard.
- **With no app in front** (the Home Screen, the lock screen) the foreground is SpringBoard, as in the runner, and its own windows are the
  tree (`bundle_id: "com.apple.springboard"`): an alert over the Home Screen is its modal, and a Home Screen with none usually says `null`.
- **A view service is its host.** With SafariViewService (or another service whose content is a remote view in the host's tree) in front,
  the identity is keyed by the host app, found through the host's `native.remote_app`, and the service's windows are read after the host's.
  A service whose host can't be found (no window's tree names it) is keyed by the service itself and only its own windows are read.
  That is safe, a key that never names a wrong app, but it is a different key from the host's.
- **Alerts have the runner's names**: an alert (element type 7, or the view of an alert controller, `_UIAlertControllerView` or
  `_UIAlertControllerPhoneTVMacView`, which is what the helper reports a system alert as) is `UIAlertController`, a sheet (type 5) is
  `UIActionSheet`, and no frame says an `XCUIElementType*` name. The sheet type (5) is asked first, so an element of type 5 on an alert controller's view is a sheet. `UIPopoverPresentationController` isn't matched (the runner never emits it;
  a popover is told by its dismiss region). A real `UIAlertController` action sheet can't be told from its alert: on iOS 27.2 its view is `_UIAlertControllerPhoneTVMacView` with element type 3, the same class and type as an alert's, with the same layout and action views (#4617), so it is named `UIAlertController` and only a node of type 5 (or of the class `UIActionSheet`) is a `UIActionSheet`. SwiftUI's `confirmationDialog` (a popover on iPhone) is a popover titled after its first label, as AutoMobile's rule gives.
- **A navigation bar with only an identifier has no title**: AutoMobile's text is a node's `text`, never its resource id, and so is a frame's
  (its `label`). The iPad's bar of a screen titled "Home" has `identifier: "Home"` and no title child; the screen is named by the selected
  tab (`medium`), and without a selected tab it has no identity.
- A class matches when `native.base_class` or `native.class` is the UIKit name, or, for navigation bars (21), static text (48), tab bars
  (22) and buttons (9), when `native.automation_type` is that element type's number. A node's text is its trimmed `label`
  (`snapshot.label`), its resource id its `identifier`. The keyboard's keys are not read (the keyboard is a window of its own).
- It is stamped when the frame is built, so `watch` diffs say `screen_identity` when it moved and a receiver applies it as it does Android's.

The SDK's route goes before these, except under an alert or sheet ([above](#naming-the-screen-android), #4553).

### Supplementing from uiautomator

`supplement: true` on `observe` (#4468, Android, not `backend: stock`; a watch can't, as a dump takes seconds
and takes the reader's connection) is AutoMobile's fallback for a frame short of nodes: when the frame is
short, it reads `uiautomator dump` (the reader's connection handed over and given back, as `backend: stock`
does) and merges what the dump has that the reader didn't. The dump is read only when the frame is
short: a window of display 0 (a view's display) has no root and it is the active window
(`active_window_null_root`) or the primary one (`app_window_null_root`), the same reasons as `incomplete`.
For `no_app_window_root` no window is there to take the nodes and nothing is merged.

- The app is the one in front, read with `dumpsys activity` before and after the dump (AutoMobile's
  `getForegroundApp`): when it can't be read, or isn't the same twice, or the frame's primary window names another
  package, nothing is merged and `supplement.why` says so. The nodes are those of the dump's window of that
  package, with a box, that the reader didn't read (not the same package, class, resource id, text, description and
  bounds: AutoMobile's `nodeKey`). They go under the window with no root, which takes the package as its `app`, loses
  its `incomplete` and has a `uia:root` group as its root.
- Each is **coordinate-only**: `native.source: "uiautomator"` and `native.coordinate_only: true`, no
  `actions`, and the dump's key prefixed `uia:`, which no reader knows, so `act` answers `stale` and
  `tap` at its `bounds` is how to use it.
- The frame says `sources: ["uiautomation", "uiautomator"]` and `supplement: {merged: true, source, reason,
  window, nodes, package}` (`package`: the app in front the nodes were taken for); a frame it didn't change says `supplement: {merged: false, why}` (the frame isn't short, nothing
  to merge, the dump couldn't be read). `incomplete` stays: the frame is the reader's plus a dump.
- The dump follows the reader's read by a second or two: a screen of the same app that changed between them merges
  nodes of the newer one.

## The envelope

Every observe frame is one envelope:

| Field | Type | Meaning |
| --- | --- | --- |
| `wire` | integer | The format version: `1` for this page. |
| `frame` | string | `observe` (this envelope) or `diff` ([Diffs](#diffs)). |
| `platform` | string | `android` or `ios`. |
| `device` | string | The device as simee names it (the running emulator's serial, such as `emulator-5554`, or the simulator's UDID). |
| `epoch` | string | The reader instance: a value the reader picks when it starts, different on every start. `seq` is only meaningful within one `epoch`. |
| `seq` | integer | The reader's read counter. It grows by one per read within an epoch; a diff's `base_seq` names one. |
| `captured_ns` | integer | When simee received the read, on the host's raw monotonic clock (`sim_hostclock::mono_ns()`). |
| `device_uptime_ms` | integer | The device's uptime when the read ended (Android `SystemClock.uptimeMillis()`; iOS the host's uptime clock, `CLOCK_UPTIME_RAW`, which a simulator's processes read as theirs, taken when simee received the read). |
| `source` | string | The reader: `uiautomation` (Android), `uiautomator` (Android's stock path) or `axserver` (iOS). |
| `read_ms` | integer | How long the read took on the device. |
| `automation` | boolean | iOS only: whether the device's automation mode was on at the read ([Automation mode](#automation-mode-ios)). It changes what the trees hold. Absent on Android, and on an iOS runtime whose helper can't say. |
| `displays` | array | One `{id, width, height, scale, rotation}` per display that has windows (see [Bounds and scale](#bounds-and-scale)); on Android also `insets` where the native reader has them ([Display geometry](#display-geometry-android)), and `rotation` is absent when the display changed during the read; on iOS `safe_area` ([Safe area](#safe-area-ios)). |
| `errors` | array | iOS only: one `{pid, app, error}` per process whose read failed (an app or SpringBoard whose accessibility server isn't loaded yet; `app` is its bundle id or null, `error` the reader's reason). The other processes' windows are still in the frame. A failed interface orientation read is one more entry, `{pid: null, app: null, error}`, and the frame keeps the last `rotation` read; so is an interface that kept turning while it was read (`rotation` is then null). `[]` when every read worked; absent on Android. A diff carries `errors` (the whole list, `[]` when it recovered) when it changed. |
| `backend_used` | string | `observe`'s answer only, not a feed's frames: `native` or, on Android, `stock` ([Commands](#commands)). |
| `focus` | object or null | `{window, node}`: the window id and node key with input focus, or null when no node has it. |
| `keyboard` | object | The software keyboard's state: `{shown, window, type, return_key, return_label}` (see [Keyboard](#keyboard)). |
| `a11y_focus` | object or null | Android: `{window, node}`, the node with accessibility focus (TalkBack's cursor, the `accessibility_focused` flag), or null; `focus` is input focus. The host derives it from the windows it holds. |
| `primary_window` | object or null | Android: `{window, app}`, the window AutoMobile takes for the app in front (`pickPrimaryAppWindowId`, [below](#the-frames-own-fields-android)), else the active window; `app` is its package. Null with no window. Derived on the host. |
| `window_state` | object | Android: `{package, class}` of the last window-state event the reader saw (a new activity or dialog in front). Left out until the reader has seen one. |
| `foreground_activity` | string or null | Android: `<package>/<class>` of the activity in front, from `window_state` ([below](#the-frames-own-fields-android)); null when unknown. Derived on the host. |
| `screen_identity` | object or null | AutoMobile's `screenIdentity`, the screen the device says it is showing: `{platform, source: "heuristic"\|"sdk", confidence: "high"\|"medium"\|"low", key, components}`. Android: the foreground app window's pane title ([below](#naming-the-screen-android)), null when it sets none (always null on the stock `uiautomator` read, which can't see one). iOS: the navigation title, selected tab, alert or popover, focus and keyboard ([below](#screen-identity-on-ios)), null with no signal. Derived on the host from the tree already read, or in `observe` the route the app's AutoMobile SDK reported. |
| `hidden_regions` | array | Android: the parts of a Compose screen whose content the tree likely lacks, `{window, bounds, reason, area_percent}` each ([below](#hidden-regions-android)). Left out when there is none. Derived on the host. |
| `view` | object | `{name, display, api}` of the [view](#automobiles-view-android) applied to this frame, when one was (`name`: `automobile`, or `raw` for the reader's frame cut to a [display](#one-display-android)); absent on a frame as the reader read it. `api` is the device's API level the rules were chosen for (wrapper pruning is on from API 30); null says it couldn't be read, after two tries, and the API 30+ rules were assumed. |
| `other_displays` | array | With `view: automobile` and `display: all`: the view of every display but the active one, by id, each a frame of this format |
| `incomplete` | string | A view's reason a window it read has no tree: `active_window_null_root`, `app_window_null_root` or `no_app_window_root`. Absent when the tree isn't short. |
| `covered` | array | A view's subtrees dropped for being covered (95% or more) by another window's nodes, outermost node of each (at most 64): `{window, node, label, bounds, by: {window, node, label}, nodes}`, `by` the node that covers it most and `nodes` the subtree's named nodes (a text, description, resource id or tag; written as a window's nodes, without children; at most 64 of a subtree and 512 of a view; a record the caps cut says how many it left out in `nodes_omitted`), which a selector reads. A tap that names only such a node is refused with the covering window named (#4527) instead of finding nothing. Absent when nothing was dropped. The list is capped, so a frame that dropped more says how many it leaves out in `covered_omitted`. |
| `covered_omitted` | integer | How many dropped subtrees `covered` leaves out past its cap of 64 (#4539); absent when it holds them all. |
| `truncation` | array | A view's reasons a read stopped short (`max_children`, `max_depth`, `max_nodes`, and the reader's own: `root_timeout`, `read_busy`, `window_list_timeout`). Absent when it didn't. |
| `sources` | array | `["uiautomation", "uiautomator"]` when `supplement` merged a dump's nodes. |
| `supplement` | object | What `supplement: true` did ([below](#supplementing-from-uiautomator)). |
| `windows` | array | Every window on every display, topmost first (see [Windows](#windows)); a view's, of one display, bottom first. |

## Bounds and scale

Every `bounds` is `{x, y, width, height}` in integer pixels of the window's display, the same space
`tap` takes and the same shape as `a11y_tree`'s bounds. A display's `width` and `height` are its size
in pixels as it is turned. `scale` is pixels per point.

- Android: pixels are the display's pixels. `scale` is the display's density in dpi divided by 160.
- iOS: pixels are the screen's framebuffer pixels. `scale` is `UIScreen.nativeScale`, which maps
  points to framebuffer pixels; it differs from `UIScreen.scale` under Display Zoom, and is read from
  the device at each observation. Display Zoom also stretches the picture a little more along the
  screen's long side (a zoomed iPhone 17: 1206/320 = 3.769 across, 2622/693 = 3.784 along), so boxes on
  the main screen use each side's own ratio, and `scale` is the one across. The helper reads
  frames in points and converts each edge, not the size: `x = round(left * scale)`,
  `width = round(right * scale) - x`, and the same for `y` and `height`, where `round` rounds half away
  from zero. Neighboring boxes then stay touching after rounding.

Dividing a pixel box by `scale` gives points, within half a pixel of what the helper read.

`rotation` is how far the display's content is turned from the display's natural orientation, in
clockwise quarter turns, 0 to 3. The content turns the opposite way to the device: turning a phone a
quarter turn counterclockwise makes the content turn clockwise, which is `1`.

- Android: `Display.getRotation()`, the `Surface.ROTATION_*` constant (`ROTATION_90` is `1`). Absent (null) when the display changed while the read ran ([Display geometry](#display-geometry-android)).
- iOS: the interface orientation of the scene the windows are in (not the device orientation, which
  can be face up or locked): `portrait` 0, `landscapeRight` 1, `portraitUpsideDown` 2, `landscapeLeft`
  3 (`UIInterfaceOrientation.landscapeRight` is `UIDeviceOrientation.landscapeLeft`, the device turned
  a quarter turn counterclockwise). simee reads it from the screen's own `uiOrientation`
  (SpringBoard's, through CoreSimulator) at every frame, so a rotation by anyone shows in the next
  one, and the display's `width` and `height` are the portrait screen's swapped when it is
  sideways (an iPhone 17 is 1206x2622 turned 0 or 2 and 2622x1206 turned 1 or 3). An app's window
  bounds are already in that turned space; SpringBoard gives its windows in the portrait screen's
  at every turn, and simee turns them (home screen icons, the Dock, the status bar, prompts).
  The turn is read before and after each read, and a read it changed under is made again, three times
  in all; one that still turned has `rotation` null and says why in `errors`, and `act` on it is
  `stale` (#4455). The feed also reads when the screen itself says it turned (cause
  `{"source": "rotation"}`): an app that turns doesn't always post a notification, and one turned
  from one landscape to the other changes no box.
  Where the device can't be opened for that read, the frame keeps the last `rotation` read (0
  before any) and says why in `errors` (`pid` and `app` null), rather than turning to portrait.
- iOS, an unfolded iPhone Duo (#2998): the display is the inner screen, 2853x2007 at `rotation` 1
  (its landscape panel is stored portrait, 2007x2853, and turns as its screenshot does). An app's
  windows and their popovers and menus are laid out upright already; SpringBoard's inner-screen
  windows (home screen, dock, switcher) are read in the stored panel's space and are turned to the
  display's, so every box on that screen is in the pixels `tap --display inner` takes. The outer
  screen's SpringBoard windows (1398x2034, dark while unfolded) are still listed as read.

### Safe area (iOS)

`displays[0].safe_area` is what a full-screen app keeps clear of, in the display's pixels as it is
turned (#4454): `{source, insets: {top, bottom, left, right}, cutout?: {x, y, width, height}}`, the
`cutout` being the notch or Dynamic Island. `source` is `measured`: the insets are what an app was
given on a booted simulator of the same device type in that orientation (`sim_core::ios_display`), not
read from this device, since only an app's own scene has them. They are the same numbers the `safe_area`
method answers. An app in a smaller iPad window has insets of its own, which these are not. Left out
for a device type with no measured row and for an iPhone Duo's inner screen.

### Display geometry (Android)

The native reader describes each display beside its pixels (#4464, #4473), as AutoMobile's
observation does. The stock path's dump gives none of it; its frames get `insets` only, from `dumpsys window displays`
(below), and keep `rotation` as the dump has it.

- `rotation` is the display's `Surface.ROTATION_*` as the read began. It is left out (null) when the
  display could have changed while the read ran: the reader counts display changes (a display added
  or removed, or changed in its size or rotation) from before the window list to the end of the last
  window, and drops `rotation` if the count moved, if the rotation read at the end is another one, or
  if the events before the check couldn't be drained (AutoMobile's `RotationProvenanceTracker`: the
  count also catches a turn there and back, which the two rotations alone don't). The display's
  `insets.display_cutout_info` is then `unknown` with no bounds, as AutoMobile's. A release whose hidden
  display listener can't be registered compares the two rotations only (the reader says so in its
  log); AutoMobile nulls the rotation then.
- There is no `logical_width` or `logical_height` (AutoMobile's logical size beside the real one, #4473).
  `Display.getRealSize` (what `width` and `height` are) is already the logical size on every API the
  reader supports: `DisplayInfo`'s `logicalWidth` and `logicalHeight`, with `wm size` applied and
  turned with the rotation, and the pixels a tap is in. Another size to send would be the panel's
  (`Display.Mode`'s physical size), which nothing in a frame is in, so the reader doesn't send one.
- `insets` is AutoMobile's `ObservationInsetsInfo` in simee's names, API 30 and later (absent below, and
  where the window manager can't be read in time, or its dump can't be read or parsed: the frame is
  sent without `insets`, and the reader says so once in its log). Every edge is `{top, bottom, left, right}` in the
  display's pixels as it shows (`units: "physical-pixels"`). `source` is `window-manager-dump`: the
  reader reads the `window` service's `dump displays` (what `dumpsys window displays` prints) in its
  own process on every capture (a bar an app has just hidden is hidden in the frame, and the tap rule below judges by that; no
  accessibility event is known to say a bar was hidden (the bar's window stays; its inset source stops being visible),
  so a dump isn't reused between captures on the window state, and it costs one
  `system_server` call per capture, which `docs/benchmarks-pending.md` lists as not yet measured, #4571), and takes the `InsetsSource` lines of each display as
  `WindowInsets` would: on each side the largest source of the type. The dump of API 35 and 36 is the
  recorded one; the older shapes are read by the same lines (`ITYPE_*` names, `mFrame=`) and are not
  recorded yet.

  | Field | Meaning |
  | --- | --- |
  | `system_bars` | `{visible, stable}`: the status bar, navigation bar and caption bar where they show now, and where they could be while hidden |
  | `display_cutout` | the cutout's edges |
  | `display_cutout_info` | `{classification, bounds?}`: `none`, `notch` (one broad shallow box along an edge), `hole_punch` (one small box clear of every edge) or `unknown` (anything else, several boxes included, which keep their `bounds`); `bounds` are `{x, y, width, height}` from `Display.getCutout()` |
  | `system_gestures`, `mandatory_system_gestures` | the areas the system takes gestures in |
  | `tappable_element` | the part of the bars that takes touches: the bar's height on three-button navigation, 0 at the bottom on gesture navigation |
  | `system_chrome` | `{visibility, status_bar, navigation_bar}`: `visible` or `hidden` for each bar, and `partial` for the pair when one shows |

On the stock path (#4568) the same dump is read on the host (`sim_a11y::window_insets`, which `sim-core`'s `safe_area`
shares): the sources, their types, sides, visibility, the largest-source rule, the cutout's shape and the API 30 floor are
the native reader's, line for line, and a frame from either reader of one screen has the same `insets`. The read is
one `adb exec-out` as before: the device runs `getprop` and, on API 30 and later, `dumpsys window displays | grep`
after the uiautomator dump (so the insets are never older than the frame). What the host adds is that the dump must
describe the screen the frame does: a display has no `insets` when the dump is missing, cut short (it ends with a
marker line the shell prints last), from a device below API 30 or the API level can't be read, has no
section for the display or no `DisplayFrames` line in it, or its `DisplayFrames` size or rotation is not the
frame's (the display turned between the two reads). A frame without them is the frame as before; a failed
dump never fails the read. Differences from the native reader: the cutout's boxes are the `mDisplayCutout=` bounding rects of the
dump (the native reader asks `Display.getCutout()`), a section with no such line reads as `unknown`, and a waterfall-only
cutout (no boxes) reads as `none` where the framework's reads as `unknown`; the stock frame's size of a non-default
display is the box of its windows, so a secondary display seldom matches its `DisplayFrames` and has no `insets`.

A hidden bar (an immersive app) reads as not visible: it leaves `system_bars.visible` and
`tappable_element`, stays in `system_bars.stable`, and `system_chrome` says `hidden` for it (`partial`
for the pair when one shows). The read costs a binder dump of the window manager per observe; no
number is claimed for it (docs/benchmarks-pending.md).

A tap on an Android node is judged against `system_bars.visible` (the tap point, under [The stock path](#the-stock-path-android);
`sim_a11y::android_bars`, AutoMobile's `resolveAppTapUnderSystemBar`): the point is left alone when
its row is clear of the bars. A point under the status bar or the navigation bar moves to the middle
of the rows of the node's visible box the bars leave, and a node wholly under the status bar, or under
a navigation bar whose `tappable_element.bottom` is above 0, is refused naming the bar and nothing is
sent. A gesture navigation bar takes no touch, so a node inside it is tapped where it is. Only the
windows of an app (`app` windows and `alert` windows that aren't `TYPE_SYSTEM` ones, not SystemUI's) are judged, only on a display with
`insets`, and there is no option to turn it off, as in AutoMobile. A coordinate `tap` has no node box
to move within and is not judged.

## Windows

| Field | Type | Meaning |
| --- | --- | --- |
| `id` | integer | The window's id, stable while the window lives. Node keys are unique within it. |
| `kind` | string | `app`, `system`, `keyboard`, `alert`, `status_bar` or `overlay`. |
| `pid` | integer or null | The owning process, when the platform says. |
| `app` | string or null | The package (Android) or bundle id (iOS) of the window's content. |
| `bounds` | object | The window's box, in pixels of its display. |
| `display` | integer | The id of the display the window is on, one of the envelope's `displays`. |
| `layer` | integer | The window's stacking layer, higher on top (Android `getLayer()`, iOS the window level). |
| `active` | boolean | The window the user is interacting with. |
| `focused` | boolean | The window has input focus. |
| `title` | string or null | The window's title, when the platform gives one. |
| `pip` | boolean | The window is in picture-in-picture. |
| `origin` | string, absent unless `kind` is `alert` | Android: the kind the window had before its tree showed a dialog, `app` or `system` (`TYPE_SYSTEM`). The tap rule under the bars skips an `alert` whose origin is `system`. Sent, not hashed. |
| `truncation` | array of strings, absent when empty | Android: why the reader left part of this window's tree out (#4463): `max_depth`, `max_nodes`, `max_children`, `root_timeout` (the call for its root took over 1 500 ms, so it has no tree), `read_busy` (the read couldn't start: every pool worker is stuck, so it has no tree) or `window_list_timeout` (the window list did, and this is the active window alone). Sent, not hashed. |
| `hash` | string | The window's structural hash (see [Hashing](#hashing)). |
| `incomplete` | string | Android: why `root` is null: `null_root` (the framework gave no root: the app blocks accessibility, or the window is closing), `read_failed` (reading it threw), or `root_timeout` or `read_busy` (the read timed out or never started, also in its `truncation`). Absent when the window has a root. Not hashed. |
| `root` | node or null | The window's tree; null when the window has no content to read (one being torn down). |

On Android the kind comes from `AccessibilityWindowInfo.getType()`: `TYPE_APPLICATION` is `app`,
`TYPE_INPUT_METHOD` is `keyboard`, `TYPE_SYSTEM` and `TYPE_SPLIT_SCREEN_DIVIDER` are `system`,
`TYPE_ACCESSIBILITY_OVERLAY` and `TYPE_MAGNIFICATION_OVERLAY` are `overlay`. Android has no window
type for a dialog, so an `app` or `system` window is `alert` when its tree shows one (#2431):
AlertDialog's title or buttons (a node whose resource id is `<package>:id/alertTitle`, or
`android:id/button1`, `button2` or `button3`, which the platform's, AppCompat's and Material's
dialogs all use), or the permission controller's or package installer's grant dialog
(`<package>:id/grant_dialog` or `<package>:id/permission_*_button` in a `*.permissioncontroller` or
`*.packageinstaller` package). The ids are the same in every language. A window kind is never
`status_bar` on Android (see the gaps).

On iOS (`sim_core::a11y::ios_wire`) the helper's window decides it: a window showing an alert
(SpringBoard's alert window, or an alert controller's view) is `alert`, the software keyboard's is
`keyboard`, SpringBoard's others are `system` (the home screen's widget renderer,
`com.apple.chrono.WidgetRenderer-Default`, which RunningBoard lists as an app on screen, is
SpringBoard's: `sim_core::a11y::ios_ax::springboard_hosted`), and an app's are `app`. A window's `id` is FNV-1a of
its key (`<bundle>/<class>[n]`, the n-th window of that class in its process) in 31 bits, so it is
the same on every read while the window lives; a clash within one frame takes the next free id.
The helper doesn't read window levels yet, so windows are ordered by kind (alerts, each with its own app's keyboard over it, a notification banner, Control Center, which
SpringBoard has a window for only while it is open, the keyboard, the cover sheet while it shows Notification Center or the lock screen, apps', SpringBoard's), each kind in the helper's order, and `layer` is that position. `active` and
`focused` are both the window that holds the focus (open Control Center or cover sheet with no alert up and no field edited in it, else the edited field's, else an alert, else the
first app window, else SpringBoard's first window: the home screen or the lock screen). `title` is null and `pip` false.

## Nodes

A node is `sim_core::a11y::A11yNode` (the schema `a11y_tree` answers, `docs/api.md` "Accessibility
tree"), with two additions:

- `key` (string): the node's identity, unique in its window and stable while the element lives, so a
  node that moves or changes its text is one update, not a removal and an addition.
- `native` (object): fields only one platform has. Android puts its flag names in `native.flags`; iOS
  puts its traits in `native.traits`.

`visible` is left out unless it is `false` (#4264, iOS): the element's box lies wholly outside a scroll
view or list that holds it, or it is in a list row that does. iOS lists every row a list has loaded, each
at the place it would be drawn, so a hidden row's box can lie over a control that is on the screen: don't
tap by such a box, scroll to the element first. It isn't hashed. Android gives a row like that an empty
box instead, and a neighbor card a carousel shows past its own edge reads `false` too, as XCTest has it.

An observe frame's nodes also carry `id`, the node's path from its window's root (`0`, `0.2.1`), and
`order`, its position in a depth-first, pre-order walk of its window, from 0. Neither is an identity
across reads: inserting one row changes the path and order of every node after it. So neither is sent
in a diff or hashed; a receiver derives both from the tree it holds. Bounds are pixels, as above.

### Keys

- Android: the source node id (`AccessibilityNodeInfo.getSourceNodeId()`, reached by reflection): the
  virtual descendant id in the high 32 bits and the view's accessibility id in the low 32, as
  unpadded lowercase hex (Java's `Long.toHexString`). An ordinary view has virtual id -1, so its key is
  16 digits starting `ffffffff` (`ffffffff0000002a`); a virtual child's is shorter (`30000002a`). When
  the id can't be read, the key is `p` and the node's path (`p0.1.2`). A key already used in the
  window gets `#1`, `#2`, ... appended.
- iOS: the node's structural path from its window down (`sim_core::a11y::ios_ax`): the window's
  key, then per level `<role>#<identifier>` when the identifier is unique among its siblings of that
  role, else `<role>[n]`, the n-th sibling of that role (`/`, `[`, `#` and `%` in a segment are
  percent-escaped): `com.apple.Preferences/UIWindow[0]/group[0]/list[0]/list_item#General`. The AX
  element's own identity isn't stable (a rebuilt SwiftUI row gets a new one, and one element can be
  reached from two parents), so it isn't the key and isn't sent. A key already used in the window
  gets `#1`, `#2`, ... appended. A row inserted above its siblings of the same role shifts the
  `[n]` of those below it; an identifier keeps a node's key across that.

### Android text and content description

An Android node can have both text and a content description, and `A11yNode` has one `label`. `label`
and `value` follow `a11y_tree`'s rules (a text field's text is its `value`), and the raw strings are
also kept in `native`: `native.text` is `getText()` and `native.desc` is `getContentDescription()`,
each when not empty. A client that needs both reads them there.

### Roles of links and web content

A node's `role` is `link` for a link the platform gives as a node of its own: on Android a web link
(a node whose `native.web_role` is `link`, whatever its class: Chrome and the WebView give an `<a
href>` as a `View` holding a `TextView` of its label, and the `View` is the link), on iOS an element
with the link role or trait (web content's links, SwiftUI's `LinkElement`, a UIKit text view's link
subelements). A link inside a text is also a range in that text's `native.links` (below). Android
gives a `TextView`'s `ClickableSpan`s as ranges only, never as nodes, so no Android node of a native
view is `link`; and `native.url` is null for a link that isn't web content.

Web content (a WebView, Chrome, Safari, `SFSafariViewController`) is in the tree through the
accessibility tree alone, with no script run in the page: on Android its nodes are the WebView's
virtual descendants under the node whose role is `web` (Chromium's `rootWebArea`); on iOS they hang
under the `AXRemoteElement` the web content process (`native.pid`) draws ([iOS native
fields](#ios-native-fields)). Checked on an API 36 AVD (Chrome showing example.com) and an iPhone
17 on iOS 27.2 (Safari, the same page): the page's text and its "Learn more" link, with its URL, on
both. Android's `backend: stock` (`uiautomator dump`) carries no node extras, so a web link there reads `group` with no `web_role` or `url` ([The stock path](#the-stock-path-android)); iOS's `backend: stock` is `unsupported`.

### Android native fields

| `native` field | From |
| --- | --- |
| `flags` | the set flag names: `clickable`, `long_clickable`, `focusable`, `focused`, `accessibility_focused`, `scrollable`, `checkable`, `checked`, `selected`, `enabled`, `password`, `editable`, `visible_to_user`, `heading`, `important`, `multi_line`, `content_invalid`, `dismissable`, `context_clickable`, `screen_reader_focusable`, `showing_hint`, `text_entry_key`, `extras` (the node has extras AutoMobile counts: not androidx's `SPANS_` keys, not its compat boolean bitmask at `0`) |
| `text` | `getText()`, masked as one `•` per UTF-16 unit when `flags` holds `password` (#4467): the reader never sends the text of a password field, and `links` is left out for it |
| `test-tag` | a Compose `testTag` (#4466): the extra `androidx.compose.ui.semantics.testTag` (or `TestTag`, `androidx.compose.ui.testTag`, `testTag`, `test-tag`) with a non-blank value, else the first extra whose key contains `testtag` in any case, as AutoMobile reads it (`testTagFromExtras`). Compose sends a tag only to a reader that asks, so the reader asks the app for each node that offers one (API 26+); with `testTagsAsResourceId` the resource id is the tag, and nothing is asked |
| `container-title` | `getContainerTitle()` (API 34+, #4466) |
| `links` | the links in the text (#2431): one `{start, end, text, url}` per `ClickableSpan` of `getText()`, `start` and `end` in UTF-16 units of `text`, `url` a `URLSpan`'s (left out for another span) |
| `web_role` | web content's role as Chromium (Chrome and the WebView) names it in the node's extras (`AccessibilityNodeInfo.chromeRole`: `rootWebArea`, `paragraph`, `link`, `staticText`...), #2431 |
| `url` | a web link's target (`AccessibilityNodeInfo.targetUrl` in the extras), #2431 |
| `desc` | `getContentDescription()` |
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

**Password fields (#4467).** `TextView` sets `isPassword` and gives accessibility its *transformed*
text (AOSP `TextView.onInitializeAccessibilityNodeInfoInternal`, `getTextForAccessibility()` is
`mTransformed`): bullets, with the last character typed shown for a moment when the user's "show
passwords" setting is on, so the framework's own text can leak a character and the reader doesn't
rely on it. The reader and the stock path (`uiautomator dump`'s `password="true"`) replace the text
of a node with `isPassword()` by one `•` per UTF-16 unit, as AutoMobile's `CtrlProxy` does at the
source (`ViewHierarchyExtractor.kt:1656-1658`), so no frame, log or recording holds it. This comes
from the framework's source; what UiAutomation returns for a password field on API 30 to 36
hasn't been recorded on a device yet (the masking doesn't depend on it). A selector never reads a
password node's `text` or `value`, whatever its class: a password view that isn't a text input (a
custom view that sets `isPassword`) isn't matched by its bullets either (#4508, decided: no).

**Secure fields on iOS (#4622).** Every iOS reader says a secure field's value the same way, through
`ios_ax::mask_secure`: one `•` per grapheme, null when the field is empty or shows its placeholder.
That is the helper's read, the `xcui_debug` reader (a `SecureTextField` line: its value, bare or
quoted, is masked and never becomes the label) and the stock AX reader (`AXSecureTextField` as the
role or the subrole). The last two also carry `native.flags: ["password"]` and
`native.automation_type: 50`, so a selector and `set_text`'s field check see the field as secure.
Whether XCUITest prints the real text in a `value:` hasn't been checked on a simulator; the masking
doesn't depend on it.

### iOS native fields

`native.traits` is the element's `UIAccessibilityTraits`, public and private bits, as one number;
`native.automation_type` its `XCUIElementType` (1 the application, 2 a window); `native.class` and
`native.base_class` its class and its UIKit base class. The others, when the helper read them:
`placeholder`, `view_controller`, `view_controller_title`, `url`, `window_context`,
`window_display`, `native_focus`, `user_interaction_enabled`, `pid` (content another process
draws, under a remote element), `remote` and `remote_error`. A window root also carries `truncation` when its process's read hit a cap
(below), and any element `duplicate_of` when the read lists it twice (below). A remote view's content (a share
sheet's items, drawn by a view service) is read in that process's own space and moved into the
window's (#2838): its nodes carry `remote_view: true`, and the remote element hosting them
`remote_offset`, `[dx, dy]` in pixels, the move, and `remote_app`, the bundle id of the process that
draws it when that process has a window of its own in the read (`com.apple.SafariViewService` under
an app's `SFSafariViewController` or `ASWebAuthenticationSession`, #3049). Web content (WebContent,
named by `pid` only) gives its page's elements in its host process's window space, so it moves only
as its host does (`[0, 0]` in a window at the screen's origin). `act`'s tap fallback presses a placed node on its box, where an element of the remote view
spanning the view (the service's root, the share sheet's floating `Toolbar`) covers nothing; one
in another window context that observe couldn't place (no `remote_view`) is refused, nothing sent.

#### A read that hit a cap (#4449)

The helper keeps at most 50 000 nodes per process, none deeper than 256 below its root, and reads
at most 32 remote elements (a web view's page, a share sheet's view service) in a process. It used to
drop what lay past a cap without a word. A process whose read hit one now says so, in the helper's
`truncated` and on the root of every window of that process as `native.truncation`, an array of
reasons, each once: `max_nodes` (nodes dropped past the count), `max_depth` (children dropped below
the depth) and `max_remote_reads` (remote elements left unread: their nodes have `remote: true` and
no children). A remote element met a second time isn't a cap. `native.truncation` is absent on a window
whose process read whole, and on a helper that predates it. It is not an `errors` entry: the process
was read, a read again would cut at the same place (`Retry` reads again only after an error), and a
`native` field needs no change to the wire format. A diff carries it as it carries any `native`
change. Android's
reader puts its own `truncation` reasons (`max_children`, `max_depth`, `max_nodes`) on the synthetic
`application` root; iOS has no such root, so each window root has its process's. `max_depth` is
AutoMobile's name for its depth cap (`depthCapTruncationReason`); its other reason,
`background_window_unplaced`, is about a window its runner couldn't place and has no counterpart in
this reader, which reads every window the process lists.

#### The depth budget against AutoMobile's (#4520)

AutoMobile's iOS runner reads 30 levels below its root (`ElementLocator.maxDepth`) and has no node or
remote-read cap. This helper reads 256 levels and adds the two caps above. Default, the owner may
override: the 256 stays. This helper reads the accessibility server's tree, which holds every container
UIKit and SwiftUI expose and which this reader doesn't prune: the recorded reads reach 20 to 28 levels
below the app's root (iOS 27.2's Settings > Accessibility 27, its keyboard screen 28) and a share sheet
30. A cut at 30 would sit on the deepest recorded content, and the helper would drop what the screen
shows. The caps are there so a cyclic or runaway tree can't stall the helper, and `native.truncation`
says when one fired. The cost is a frame that can hold elements a read through AutoMobile's cut leaves
out. Aligning is one constant (`MAX_DEPTH` in `axserver.m`) if the owner prefers it.

#### Elements the read lists twice (#4453)

UIKit exposes some elements twice. With automation mode off, iOS 27.2's Settings lists each row both
in its list's scroll view and again in the list, with the same role, label, identifier, traits and
box and a subtree that reads alike down to its text (#3447); UIKit's own subviews show up as unlabeled
elements of one type and box. AutoMobile's iOS runner collapses the second kind
(`ElementLocator+Deduplication.swift`). Default, the owner may override: the frame **marks** the copy
and doesn't drop it, so an older frame, a diff and `act` on its key still find it. The copy has
`native.duplicate_of`, the `key` of the element it repeats (the earlier one in reading order, the one
`hit_test` and `a11y_element` answer instead). A copy is passed over, with its subtree, by `hit_test`
and `a11y_element`; `a11y_tree` and `observe` still list it. The rules (`sim_a11y::ios_dupes`), in
this order:

1. A text field's same-type wrapper is removed and its children hang under the field
   (`collapseSameTypeTextInputChildren`): a child of the same automation type with no label, value,
   identifier or placeholder, not focused, selected, checked, secure, clickable or scrollable.
   AutoMobile reads an enabled text input as clickable, so in practice only a disabled wrapper goes;
   no capture on iOS 26.5 or 27.2 has one.
2. An element with a label and a box whose whole subtree reads like an earlier element's, element for
   element (role, label, identifier, box, traits, value, enabled, selected, checked, focused), is a
   copy; its descendants go with it. One that holds more or less than the original, or differs in any of
   those, is not.
3. A leaf of the same type and box as an earlier sibling, with no label, value, identifier or
   placeholder, and not interactive, focused, selected, checked, secure or a scroll container, is a copy
   of the first (`deduplicateSiblings`).

Rule 3 groups by element type, `native.automation_type`, and not by role: a text field and a text view
are both text fields to simee and different classes to AutoMobile. `automation_type` is not AutoMobile's
class name, though: AutoMobile gives every type it has no class for the class `UIView`, so its groups
are coarser than simee's, which keeps each type apart. Without
an automation type the role stands in. What an earlier rule marked, and what is under it, is not
marked again: a copy's subtree is its original's.

The choice, **mark or drop** (#4453), stays marking (default, the owner may override). AutoMobile drops
the copy. simee's frames are held, diffed and acted on by key, so a drop would change the frame's key
set and `hash` under a caller that holds the older one, and the copy's key would stop meaning
anything. Nothing that answers a question about the screen sees a copy, though:

- `hit_test` and `a11y_element` pass a copy over, so the original answers.
- A selector (a plan step's `tapOn`, `waitFor`, swipe `container` and `lookFor`, and a `highlight` shape; the
  `act` and `observe` methods take none) doesn't match a copy or anything under
  it, as if the read had dropped it: a `selectionStrategy: unique` selector resolves on a row iOS lists
  twice, as it does on AutoMobile's frames, and a copy has no selector of its own (`for_node` answers
  nothing). `unique` also counts one
  row once when iOS 27.2 nests a cell, the content it draws (same identifier and label) and that
  content's text (the label, no identifier) inside each other: the answer is the outermost, the cell, for
  a tap, a look, a `container` and a `lookFor` alike. It applies on iOS only, and only inside a
  clickable element: the inner one has the cell's identifier, or no identifier and isn't clickable. Two
  nested Android nodes that share an id and label stay two, and so do an alert's group and the button
  titled like it, two buttons under a group of their label, a button inside a clickable cell of its
  label, and a text with an identifier of its own (a share sheet's cells). Two rows that share a label
  aren't nested, so they are still two.
  This last rule is simee's own, and AutoMobile differs (#4580, both on one iOS 27.2 simulator,
  2026-12-26): on Settings' Accessibility page both tools list "Motion" as a cell and a button inside it,
  and AutoMobile refuses a `unique` tap on it ("Target ambiguous: 2 matches") where simee taps the cell.
  simee keeps its rule, since the two are one row, and says when it was used: the answer's `target` has
  `merged`, the keys of the matches it counted with the one it took. On Settings' first page the rows aren't doubled, and
  AutoMobile's `unique` tap on "General" works.
- `a11y_tree`, `observe`, a diff and `act` on a copy's key still list and find the copy, as before.

`act`'s press logic for a row read twice (#3447) is unchanged: it presses a copy through its twin.

A text input whose value is its placeholder reads as empty (`value: ""`, #4494), because iOS 27.2 reads an
empty field's placeholder out as its value and the read has no second signal that tells it from text
the user typed (the recorded fields carry the same `value`, `placeholder` and traits either way). Text
typed that equals the placeholder letter for letter therefore reads as empty too (#4503): on an iOS 27.2
simulator, Settings' search field reads the same empty and with "Search" typed (#4580). An empty
`UITextField` without a placeholder is `""` as well; an empty `UITextView` is null (#4580).

`native.links` (#2431) has Android's shape, `{start, end, text, url}` with `start` and `end` in
UTF-16 units, over the node's `label`, or its `value` when it is a text field or has no label (a
UIKit text view's paragraph element holds its text in its value). iOS gives a text's
inline links as child elements with the link role (SwiftUI's `LinkElement`; a UIKit text view's
`UIAccessibilityLinkSubelement`, a child of the view's paragraph element), not as ranges, so simee finds each child's label in the text, in order, each search
starting after the last match; a link whose label isn't in the text is left out, and `url` is the
child's own `url` when the helper read one (SwiftUI's links have none). The children stay in the
tree. A link's own text isn't searched (web content gives a link a link child with its label).
Seen on iPhone 17 simulators, iOS 26.5 and 27.2: Settings' Privacy & Security header, "Learn
more…" at 106 to 117; and on iOS 27.2 Safari's first-launch sheet, a UIKit text view whose
paragraph has "About Safari & Privacy…" at 81 to 104.

Actions are Android's names in snake case (`click`, `scroll_forward`, `set_text`). A custom action is
`custom:<label>`, or `custom:<id>` with the action's numeric id when it has no label.

## Keyboard

The envelope's `keyboard` (#2431, `sim_a11y::keyboard`) is the software keyboard's state, read from
the frame's windows and focus, so a receiver that holds the frame can derive it the same way. Android's
reader doesn't send it: simee's client adds it to each observe frame, and to a diff when it changed.

| Field | Type | Meaning |
| --- | --- | --- |
| `shown` | boolean | A `keyboard` window is on screen with a non-empty box (on iOS, one holding a keyboard element: the window outlives the keyboard). |
| `window` | integer or null | That window's id. |
| `type` | string or null | The layout: `text`, `number`, `decimal`, `phone`, `email`, `url` or `datetime`; null when the keyboard is hidden or the layout can't be told. |
| `return_key` | string or null | The return key's kind, lowercase: `return`, `go`, `search`, `send`, `done`, `next`, `previous` (Android), `join`, `route`, `google`, `yahoo`, `emergency_call` or `continue`; null when the keyboard is hidden or its kind can't be told. |
| `return_label` | string or null | The return key's label as the keyboard shows it (translated). |

- Android: `type` is the focused field's `native.input_type` (`InputType`'s class and variation:
  `TYPE_CLASS_TEXT` is `text`, its URI variation `url` and its email variations `email`;
  `TYPE_CLASS_NUMBER` is `number`, or `decimal` with `TYPE_NUMBER_FLAG_DECIMAL`; `TYPE_CLASS_PHONE`
  `phone`; `TYPE_CLASS_DATETIME` `datetime`). A password field's layout is its class's. The return
  key is the IME's action key when the IME exposes its keys to accessibility: Gboard's (the Google
  APIs images' keyboard) is the node `<package>:id/key_pos_ime_action`, whose label is the
  translated action (`Search`), so `return_key` is read from its English label (`Enter` is
  `return`) and is null in another language, with `return_label` still set. An IME that doesn't
  expose its keys gives null for both. The `keyboard` method answers more: its `return_key` is the
  focused editor's action (`imeOptions`), in any language and with any IME (#4260).
- iOS: a field's `keyboardType` isn't exposed (the helper reads the same attributes and traits for
  every type), so `type` comes from the keys. Letters are a text keyboard's letters plane: `email`
  with an `@` key, `url` with `/` or `.com`, else `text` (a web search or ASCII-capable keyboard
  reads `text`). A text keyboard switched to its numbers or symbols plane (a plane key, identifier
  `more`, and no letters) is reported as `text`: that plane is the same for every text field, so
  `email` and `url` can't be told there, and a numbers-and-punctuation field shows it too. A pad
  without a plane key is `phone` with `+`, `*` or `#` or with two keys besides the digits (its
  `Shift` key and delete; the number pad leaves that place blank), `decimal` with a decimal
  separator, `number` with digits. The return key is the key whose identifier is one of
  `UIReturnKeyType`'s titles (`Return`, `Go`, `Search`, `Send`, `Done`, `Next`...), the same in
  every language; its label is the translation iOS shows (`search` for the `Search` key in English).

  `type` can change while the user types: an email or URL field reads `email` or `url` on the letters
  plane and `text` while its 123 plane is up, then back, because the 123 plane is the same for every
  text field. The reader keeps no state between frames (each frame's keyboard is read from that frame
  alone, so a receiver holding a frame derives the same answer), so it doesn't remember the letters
  plane's type; a client that needs it holds the last non-`text` `type` for the focused node's `key`
  and resets it when `focus` moves to another node (#2837).
  The phone-pad rule relies on the number pad's blank key, in the place of the phone pad's plane key,
  having no label; the captures in `crates/sim-a11y/testdata/a11y-ios-keyboard-keys-*.json` pin it, and
  each new iOS runtime needs its capture added (docs/ios-versions.md).

## Hashing

Each window carries a hash so a receiver can check that the tree it built from diffs is the tree the
reader saw. A sender and a receiver written in different languages must get the same bytes, so the
input is defined to the byte.

**What is hashed.** A value built from the window:

- The window's `kind`, `pid`, `app`, `bounds`, `display`, `layer`, `active`, `focused`, `title`,
  `pip` and `root`. Not `id` (a window resent under its id hashes the same) and not `hash`.
- For each node, its `key`, `role`, `label`, `value`, `hint`, `identifier`, `bounds`, `enabled`,
  `focusable`, `focused`, `selected`, `checked`, `heading`, `actions`, `native` and `children` (the
  child nodes, in order, built the same way). Not `id`, `order` or a diff's `child_keys`.
- Only those fields: a field added later in v1 isn't hashed, so a receiver that doesn't know it still
  agrees. `native` is hashed whole, every member it holds.
- A member whose value is null is left out, so null and absent hash the same. An empty string, array
  or object is kept. The exception is a node's `children`: absent or null, it hashes as `[]`, the
  leaf a receiver rebuilds, so a sender may leave it off leaves.
- Numbers are the value a JSON parser reads from the text sent (the nearest IEEE 754 binary64), so a
  sender hashes what it writes, not a more precise value it holds in memory.

**The bytes.** The value is written depth first, each part as a one-byte ASCII tag and its payload:

| Value | Bytes |
| --- | --- |
| null (in an array) | `n` |
| false, true | `f`, `t` |
| number | `d`, then the binary64 value in 8 bytes, big-endian; `-0` is written as `0` |
| string | `s`, then its UTF-8 length in bytes as a 4-byte big-endian integer, then the UTF-8 bytes |
| array | `a`, then its element count as a 4-byte big-endian integer, then each element in order |
| object | `o`, then its member count (after nulls are left out) as a 4-byte big-endian integer, then each member, sorted by the bytes of its name's UTF-8: the name as a string, then the value |

There are no separators: every part's length is known from its tag, so the stream reads back one way.
Integers are numbers too (`1080` is the binary64 `1080.0`).

**The hash.** FNV-1a, 64 bits, over that byte stream, from the fixed standard offset basis
`0xcbf29ce484222325` with the prime `0x100000001b3`, never a per-process seed: for each byte,
`hash = (hash XOR byte) * prime` modulo 2^64. It is written as 16 lowercase hex digits, zero-padded.
The same tree gives the same hash on every host and in every process. Over the empty stream it is
`cbf29ce484222325`; over the one byte `a` (0x61), `af63dc4c8601ec8c`.

**Test vector.** This window (its `id`, `hash`, the root's `id` and `order`, and the null `pid` and
`value` are not hashed):

```json
{"id": 7, "kind": "app", "app": "é", "pid": null, "bounds": {"x": 0, "y": 0, "width": 2, "height": 1}, "active": true, "hash": "ignored",
 "root": {"key": "k", "id": "0", "order": 0, "role": "button", "label": "OK", "value": null, "children": []}}
```

is these 217 bytes, in hex:

```text
6f0000000573000000066163746976657473000000036170707300000002c3a97300000006626f756e64736f00000004
7300000006686569676874643ff000000000000073000000057769647468644000000000000000730000000178640000
00000000000073000000017964000000000000000073000000046b696e6473000000036170707300000004726f6f746f
0000000473000000086368696c6472656e610000000073000000036b657973000000016b73000000056c6162656c7300
0000024f4b7300000004726f6c657300000006627574746f6e
```

and its hash is `3abc1fd4a24b6e4b`. The hashes in the examples below are computed the same way.

AutoMobile's iOS hasher is the example of what not to do: it is seeded per process, stops at depth 15
and leaves bounds out, so two processes disagree and a moved element hashes the same.

The reader also keeps a second hash that leaves bounds out, to tell an animation (boxes move,
structure doesn't) from a change. That one is internal, never sent, and not bound by these rules.

## Diffs

A diff frame:

```json
{
  "wire": 1,
  "frame": "diff",
  "epoch": "9c41e07a5b2d3f18",
  "seq": 43,
  "base_seq": 42,
  "captured_ns": 918273912007311,
  "device_uptime_ms": 183669,
  "read_ms": 11,
  "windows": {
    "added": [],
    "removed": [],
    "changed": [{ "id": 12, "hash": "…", "ops": [{ "op": "update", "key": "…", "node": {} }] }]
  }
}
```

- `epoch`, `seq`, `captured_ns`, `device_uptime_ms`, `read_ms` and (iOS) `automation` describe the
  read the diff leads to, as in the envelope; `base_seq` is the read it starts from, in the same
  epoch. `automation` is on every iOS diff, changed or not, and isn't a change by itself.
- `causes` (iOS): what led to the read, each once with its count, in the order first seen (see
  [iOS triggers and settling](#ios-triggers-and-settling)). It describes the read and isn't applied;
  a receiver may ignore it.
- `windows.removed`: ids of windows that closed. Each window's nodes go with it.
- `windows.added`: whole windows, in the shape of the envelope's `windows`. An id the receiver already
  holds is a window sent whole again: it replaces the old one entirely.
- `windows.changed`: one entry per window that stays, `{id, hash, window?, ops}`:
  - `hash`: the window's hash after the change.
  - `window` (present only when one of the window's own fields changed): every field of the window
    except `id`, `hash` and `root`, plus `root`: the key of its root node, or null. It replaces all of
    the window's own fields; a field it leaves out is absent afterwards.
  - `ops`, applied in order:
    - `{op: "add", key, node}`: a node the window didn't have.
    - `{op: "update", key, node}`: a node the window has; `node` replaces every one of its fields, and
      a field it leaves out is absent afterwards.
    - `{op: "remove", key}`: the node is gone, and with it every node below it that nothing else
      still reaches (step 5d below). A sender sends one `remove` for the top of each removed subtree.
    - An op's `node` is the node's fields without `key` (the op's `key` is the node's key, given once),
      `id`, `order` or `children`, plus `child_keys`: the keys of its children, in order.
- `order` (every window id, topmost first), `displays`, `focus` and `keyboard`, as in the envelope,
  each present only when it changed. Absent means unchanged. `focus: null` means no node has input
  focus now. Android's `a11y_focus`, `primary_window`, `window_state` and `foreground_activity`, both platforms' `screen_identity`, Android's `hidden_regions`, and a
  view's `incomplete`, `truncation`, `covered` and `covered_omitted` follow the same rule: present when they changed, null (an
  empty list for `hidden_regions`, `truncation` and `covered`, 0 for `covered_omitted`) when there is none now. The reader sends `window_state`; the client
  adds the others from what it holds, as it does `keyboard`.
  `order` must be present whenever a window is added or removed.

Sending a window whole in `added` instead of as ops in `changed` is always allowed: when to do it
("changed too much") is the sender's choice, and a receiver accepts either form.

### Applying a diff

A receiver holds a frame: its epoch and seq, `displays`, `focus`, the window order, and per window its
own fields, its root key and its nodes by key, each with its fields and `child_keys`. It applies a diff
to a copy and keeps the copy only if every step passes. Any failed step refuses the whole diff: the
receiver keeps what it had and starts again from a fresh observe frame: `watch` without a cursor (not
`observe`, which does its own read, so its `seq` isn't the feed's).

1. The diff's `epoch` must be the frame's epoch and its `base_seq` the frame's `seq`.
2. The lists must not conflict: no id twice in `removed`, `added` or `changed`, and no id in more than
   one of them; within one window's `ops`, no key in more than one op.
3. Removed: each id must be a window the frame holds; it is dropped with its nodes.
4. Added: each window is stored whole, replacing a window with the same id if there is one.
5. Changed: each id must be a window the frame holds (one not removed or added in step 3 or 4). Then:
   1. `window`, when present, replaces the window's own fields and root key.
   2. Each op in order: `add` refuses a key the window has; `update` and `remove` refuse a key it
      doesn't have.
   3. After the window's last op (not after each op), walk the tree from the root key along
      `child_keys`. Every key reached must be a node the window holds, and no node may be reached
      twice (which refuses cycles and a node with two parents).
   4. Nodes the walk didn't reach are dropped: that is how a removed node's subtree goes.
6. Every added and changed window's hash, recomputed from what the receiver now holds, must equal the
   one the diff sent.
7. `order`, when present, must name every window held now exactly once. When absent, the windows held
   must be the ones the old order named.
8. `displays`, `focus` and `keyboard` replace the frame's when present. A `focus` must name a window
   held and a node in it; every window's `display` must be one of the `displays`.
9. The frame takes the diff's `seq`, `captured_ns`, `device_uptime_ms` and `read_ms`, and its
   `automation` when present.

Applying a diff to its base gives exactly the target frame.

## Watching

`watch {device, cursor?, wait_ms?, stop?, kinds?, automation?}` mirrors `prefs_watch`'s answer, `{cursor, frames,
events, events_dropped?, reset?, ended?, error?}` ([UI events](#ui-events) are `events`). The feed lives in the process that serves the call (`simee serve`, `simee mcp`, or
one CLI command), one per device, shared by every caller:

- Without a cursor, it starts the device's feed (or joins it) and answers `{cursor, frames: [one
  observe frame]}`: the base to apply what follows to.
- With a cursor this feed gave, it answers the frames after it, oldest first, waiting up to `wait_ms`
  (at most 60000; 0 or absent answers at once) for one. Each is a diff frame whose `base_seq` is the
  previous frame's `seq`. `frames: []` means nothing changed in the wait. The answer's `cursor` is the
  one to pass next.
- A cursor the feed no longer holds (the feed restarted, the reader restarted under a new epoch, or
  the diffs after it were dropped) answers `reset: true` and `frames: [one observe frame]`: the
  receiver replaces what it had with it.
- `ended: true`: the feed has ended: the reader failed (`error` says why, with its
  [code](#errors)), a `stop` ended it, or nobody read it for 5 minutes. A caller that comes back
  with the ended feed's cursor reads `ended: true` too (the process remembers its last 1024 ended
  feeds), not a reset. `events_dropped: true` beside it says the feed ended with [UI events](#ui-events) after the cursor unread.
  A call without a cursor starts a new one.
- `stop: true` with the feed's cursor ends the feed at once and lets go of its reader connection,
  and answers `stopped: true`, `ended: true` and `events: []` (with `events_dropped: true` when some were unread). A cursor whose feed had already
  ended, or that names no feed this process runs (another process's, or garbage), stops nothing:
  `stopped: false` and a `note` saying which.
  The feed keeps at most 16 MiB of diffs for callers that are behind; one behind what it dropped is
  reset.

Ending a feed closes its connection to the reader; on Android the UiAutomation server itself keeps
running, and holding the device's one UiAutomation connection, until `observe_stop` (or a reboot)
stops it, so `uiautomator dump` and instrumentation tests can't connect meanwhile.

A framework restart (`locale` with `backend: stock`, or where the guest agent can't change the
language, restarts it; so does `am restart`) ends the framework that server's
UiAutomation connection is to, and the process, started from the shell, would otherwise outlive it
and read nothing (#4524). The server holds a binder death notification on a system_server service
and exits at once when it fires (a healthy read pays nothing). A read that finds no window checks
the same binder in case the notification never came, and if it is dead the server stops serving first
(its pid file and abstract socket go, and a `framework <pid>` line in `/data/local/tmp/simee-ui.exit`
says why), answers
`restarted`, and exits a second later, so the read's second ask reaches a new server and not this one.
`locale` stops the server as it issues the restart, not after the new locales have come back (a watch
that had already reopened would lose its new server to that stop), and writes the same exit line first,
so a watch on it follows. It does this whenever the restart was accepted, however the call then ended. The next `observe`
starts a server on the new system_server, and a read that finds the server gone (`restarted`, or a
closed connection) asks once more on a new one. An open `watch` in this process follows the server
the same way: it reopens and answers `reset: true` with the new frame when the server said `restarted`,
or when its connection closed and `simee-ui.exit` has a line for the pid of the server it was on; a close at
another client's `observe_stop` still ends the feed. The file keeps the last eight such lines and a
starting server removes only a line for its own pid, so another client starting a server meanwhile
doesn't take the answer away.

The watch reopens through the same start `observe` uses (`ui_start`, then a connection), but it asks
at the very moment the old server's connection closes, when the new system_server is still coming up:
a new server's UiAutomation connect then fails with a `DeadObjectException`, and its first read may
list no window; while the system services are absent it can fail with a `NullPointerException` at connect time or a
`DeadSystemException`. The watch therefore asks again, pausing half a second between asks, for the hand-off
wait (40 s plus the device's start budget: 60 s by default, minutes in software mode), and a first
frame with no window is not given as the screen (a server that still reads none at the deadline, the
screen being off, gives that frame as it reads: it is healthy). Only failures a coming-up framework answers are
asked again (`sim_android::ui::framework_coming_up`); a busy connection, a cache directory
the server's dex can't be written to or a device that is gone ends the watch at once, saying why, and so does a framework that hasn't come back in
time (`the UI server didn't come back after the framework restarted within 60s: ...`). Ending the
feed (`stop`, `observe_stop`, idle) in the gap ends the wait and cancels the start in progress, which
stops the server process it had launched (by the pid it recorded) and removes its log, so no server comes up
later holding UiAutomation.
Callers watching one device from several feeds (views) reopen one at a time in the device's slot, so
the first starts the server and the others find it. What the watch gives is `reset: true` with one
whole frame: the diffs of the gap were not seen. `locale` stops the server itself as it issues the
restart, so the server's `simee-ui exit framework` log line only appears for a restart it was not
stopped for (`am restart`, a crash of system_server); a stopped one logs no such line.

In a process that outlives each call (`simee serve`, `simee mcp`), `observe` keeps one connection
to each device's reader and reads through it, so a warm `observe` is one round trip (#2175). When
that connection fails (the reader restarted, the device rebooted) the call checks the device, starts
the reader if it isn't running and connects anew, once; `observe_stop` closes it, and the server's
shutdown closes them all. A one-shot `simee observe` with no server running keeps nothing: its
connection and its `adb forward` close when the command ends. Calls on one device take turns (one
reader, one UiAutomation connection), so a read on a device whose reader hangs makes the next wait:
up to about 30 s, one answer limit on the kept connection and one on a fresh one.

On iOS the kept connection is the device's helper, and the device's watch feed reads through the
same helper (`sim_coresim::Watch::shared`): each settle and read takes the helper's lock, so an
`observe` during a watch waits for the read under way. A diff frame is sent only when the frame on
the wire changed: a read the watch counts as a change but that only moved what isn't sent (an AX
identity) sends nothing, and the next diff's `base_seq` is the last frame sent. A read that finds
only `automation` changed is a change: an `automation: "assert"` that joins a running feed pokes
its watch, and the next diff carries `automation: true`. When a read on the kept helper fails, the
call restarts it in place: the old helper stops (an assert's switches and marker go back) before
the new one starts, so the device never runs two and an assert never meets this process's own
marker. The feed then watches the new helper and answers `reset: true` with a whole frame under its
new epoch; a restart that fails ends the feed (`ended: true` with the error). `observe_stop` ends
the feed, waits for its thread to let go of the helper, then stops the helper.

A cursor is opaque: a client passes it back and never reads it. A client tells the two kinds of frame
apart by `frame`.

## UI events

Some UI is gone before the next read, or never on screen: a toast, a snackbar, an accessibility
announcement ("Copied", "Message sent"). Android's toasts aren't in the accessibility tree at all, and
an announcement leaves nothing behind. `watch` answers them as `events` beside its frames (#3048):
the device's reader sends each as it happens, and the feed keeps it with a cursor position, so a
caller that polls after the toast went still reads it.

- Every answer carries `events: [...]`, the events after the cursor, oldest first. A call without a
  cursor (a start or a join) answers none: what came before it isn't its. `kinds?` names the kinds
  to answer (all when left out); it filters events, not frames.
- An event takes a cursor position as a diff does, so it wakes a caller waiting with `wait_ms`
  (unless it is of a kind the caller's `kinds` leaves out: that caller waits on), but it changes no
  frame and isn't a diff: diffs keep following each other across it. Events outlive a
  `reset: true`: a caller reset to a whole frame still gets the events it hadn't read.
- The feed keeps the last 256 events; a caller behind the ones it dropped gets the rest and
  `events_dropped: true`. A feed that ended keeps none: a caller with unread ones gets the same flag. Its repeats are dropped first: an event with the kind, text and package of
  one kept less than 1 s before it (device time) is the same appearance (a live region raises one
  event per change of its views). Two toasts of the same text more than a second apart are two.
- An event: `{kind, text?, package?, class?, device_uptime_ms?, captured_ns}`. `text` is what it said,
  its pieces trimmed and joined with a space (at most 2000 characters); `device_uptime_ms` is when it
  happened on the device's clock (the clock of a frame's `device_uptime_ms`), `captured_ns` when simee
  received it (a frame's `captured_ns` clock). `sim_core::ui_events` is the normalization.

| `kind` | Android source | iOS source |
|---|---|---|
| `toast` | `TYPE_NOTIFICATION_STATE_CHANGED` whose class is `android.widget.Toast`, or that carries no `Notification`. Since API 30 SystemUI draws text toasts and raises the event with the posting app's package. | None (iOS has no toasts). |
| `notification` | `TYPE_NOTIFICATION_STATE_CHANGED` carrying a `Notification` (a status bar notification posted). | Not yet. |
| `announcement` | `TYPE_ANNOUNCEMENT` (`View.announceForAccessibility`). | `UIAccessibility.post(notification: .announcement, argument:)`: the helper's observer gets notification 1008 with the text, VoiceOver off. `package` is the posting app's bundle id when the app is on screen. |
| `snackbar` | A live region that appeared or changed what it says, holding a view whose resource id ends in `snackbar_text` (Material's `Snackbar`), or whose class is a snackbar's. | None. |
| `live_region` | Any other live region (`accessibilityLiveRegion`, Compose's `liveRegion`) that appeared or changed what it says: what TalkBack speaks without focus. A live region that empties says nothing and isn't sent. | Not yet. |

On Android the UiAutomation server sends events only while someone watches: a notification-state or
announcement event goes out from its accessibility thread at once; a content change is read on the
server's events thread (the newest change of each source waits there), which looks for a live region
at or up to 4 levels above its source, or, for a subtree change, among the first 64 nodes under it,
and takes the region's text from its first 32 nodes. Checked on an API 36 emulator (#3048): a test
app's `Toast.makeText`, `announceForAccessibility` and a polite live region holding `snackbar_text`
each came once, with its text and package.

On iOS the accessibility helper's pid-0 observer (the one `watch` reads after) also registers the
announcement notification, 1008, and sends each as an event frame with its text, never a trigger: an
announcement changes nothing on screen, so it leads to no read, and a `watch` waiting for a change
answers it at once. It arrives with VoiceOver off: once the helper has turned ApplicationAccessibility
on, UIKit posts it to the system's accessibility observers, not only to the screen reader. Its
`device_uptime_ms` is the helper's mach clock (a simulator's is the host's). Checked on iOS 27.2
(iPhone 17, 2026-12-25, #3048) with `docs/research/announcements/`, a SwiftUI app that announces every
2 s or, with `-every 0.1`, ten times a second: `simee watch --events` printed all 197 announcements
made while it ran, whichever of the two started first, each with its text and the app's bundle id, a
median 1 to 4 ms and at most 16 ms after the app posted it. One made before the watch started isn't
reported.

`simee watch --events` prints events as JSON lines with `"frame": "event"` (`--kind` picks kinds).

## Debounce

The reader's timings follow AutoMobile Android's `HierarchyDebouncer.kt`. It reads only while someone
watches, and only after an accessibility event (but for Compose, below):

1. An event marks a read pending. A pending read is scheduled after
   `max(5 ms, 250 ms - time since the last read started)`, and, while the screen counts as animating,
   no earlier than the end of the animation window. Events that come before it runs join it.
2. After a read, if its structural hash (bounds left out) is the same as the previous read's, the
   screen counts as animating, and the window ends 100 ms after that read; otherwise it doesn't count
   as animating. A read in which nothing changed at all counts as animating too; that only delays the
   next read.
3. A diff is sent only when the read differs from the last one sent, bounds included.

So the reader starts at most one event-driven read, and sends at most one unsolicited diff, every
250 ms. The one read outside that limit is the one a new watcher causes: the newcomer gets it whole and
the other watchers get a diff to it.

Compose raises accessibility events only while an accessibility service is enabled, and the reader's
UiAutomation connection isn't one: typing in a Compose field on API 36 sent the feed nothing (#4844). So
while someone watches a screen with a Compose view, the reader also reads it 500 ms after each read
(`RECHECK_MS`), event or not. A change there reaches the feed within about half a second instead of at
once, and one that comes and goes between two reads is missed.

### iOS triggers and settling

**The first read after an app switch (#4747)** waits for the app. Coming back to an app that is still running
takes about 0.2 s; a new process takes as long as the app needs to start, because an app answers no accessibility read
before then. Measured on an iPhone 17 simulator, iOS 27.2, on a loaded Mac (2026-12-25), with Settings, Photos, Maps and
Contacts: 0.19 to 0.24 s for a running app, 3.0 to 6.7 s right after a start, and 0.2 to 0.5 s five seconds after one. `launch` starts a new process unless
`restart: false`, so pass that to switch apps quickly.

The iOS reader (#2119, `sim_core::a11y::watch`, `sim_coresim::axwatch`) uses the same debounce, fed
by two trigger sources, and settles the screen before it reads:

- The helper's trigger stream: a pid-0 `AXObserver` on the system-wide element for notifications
  1000, 1001, 1005, 1017, 1021, 1072, 4002 and 5000 (spike S2, `docs/research/a11y-tree.md`). 1025 is
  left out (100+ in 6 s on an idle screen). A 1021 (an app resumed or suspended) counts only for an app
  on screen or one that was at the last 1021: background processes send several a second for about a
  minute after boot. A 4002 whose event is `RunLoopIsIdle` or `AnimationsNonActive` is an app
  answering the settle actions, never a trigger.
- simee's own calls on the device: the dispatcher pokes the device's watchers after every successful
  input-track or app-track call (`tap`, `swipe`, `type`, `launch`, `terminate`, `open_url`...), and
  `note_input` after a front end's own input, through `sim_core::a11y::watch::pokes`. The registry
  is per process: a poke reaches only watchers in the process that sent the input. An API call
  reaches the watchers of the `simee serve` or `simee mcp` that ran it. Input that the desktop
  sends itself (hand input in its window) reaches only watchers in the desktop process. A watch
  held by a separate `simee serve` or `simee mcp` (AutoMobile's path) still catches the change
  through the device's own notifications (1001, 1021, 4002), but without `simee` as its cause.
  The registry is keyed by device UDID. A call that names its device by UDID is matched without a
  lookup, and nothing more happens when nobody in the process watches that device. A call that
  names a device by name or as `booted` costs one `info` lookup, but only while something in the
  process watches a device.

Settling follows the owner's decision C: by default a read waits until no trigger has come for 300 ms
(held back at most 2 s after the first), on top of the 250 ms interval and the animation window. When
the device's automation mode is already on, the helper instead runs the run-loop-idle (`0x7fa`) and
animations-done (`0x7fb`) actions on each app on screen, one app at a time, and skips the quiet
wait. For each app it waits up to 1 s, and only for the answers to the actions that app accepted.
An answer counts only for the app being waited on, so a late answer from an earlier app or an
earlier settle doesn't end the wait for the next app. simee never turns
automation mode on for this: toggled per settle it was unreliable, and it adds container nodes (spike
S4: Settings 134 to 167).

The feed's thread waits on the watch in steps of 250 ms. A read that is already due when a step
starts runs even if the step's time is up (`Watch::next(Instant::now())` reads a due change, #2180),
so a caller polling with `wait_ms: 0` gets a change that came due, not `frames: []` forever.

A change carries its causes: each trigger the read answered, once with its count, in the order first
seen (`{"source": "simee", "method": "tap", "count": 1}`, `{"source": "accessibility",
"notification": 1021, "name": "app_switched", "pid": 812, "count": 1}`). A read that found nothing
drops its causes. A static screen gets no read: there is no idle poll. A diff frame carries its
change's causes as `causes` (`[{"source": "simee", "method": "tap", "count": 1}]`); a read the
watch saw change but the wire didn't (only what isn't sent moved) hands its causes to the next
diff, unless that diff comes more than 3 s later (past the debounce's longest hold of 2 s and the read), when they are
dropped (`sim_core::a11y::watch::HeldCauses`). Past 16 distinct causes the rest are counted in one `{"source": "more", "count": n}`.

The one read without a trigger is a retry: after a read in which a process couldn't be read (its
accessibility server not loaded yet, right after boot or launch), the watch reads again after
0.5 s, backing off to every 4 s, and stops 30 s after the first failed read in a row; a good read
resets it (`sim_core::a11y::watch::Retry`, cause `{"source": "retry"}`). The kept windows of the
failed process ([`keep_failed`](#gaps-in-the-first-cut)) are replaced once it answers.

### Apple TV, Apple Watch and Vision Pro

The same helper, built for each platform's simulator, reads all of them (#2522; checked on tvOS 26.5,
watchOS 27.2 and visionOS 27.2). A frame has the same fields and `platform: "ios"`; what differs:

- The system's windows come from the platform's shell: PineBoard on tvOS, Carousel on watchOS,
  SurfBoard on visionOS, SpringBoard on iOS.
- The home screen is an app there (HeadBoard, the watch face, RealityLauncher), so it comes behind any
  other app on screen. visionOS's always-present controls (RealityHUD, RealityChrome, the keyboard,
  notifications) come behind the home view.
- tvOS: `focus.node` is the focus engine's element, the one Select would press, in the app or in a
  system overlay such as Control Center. The focused node and the nodes focus can reach are `focusable`.
  A `click` in a node's `actions` means Select works on it; a tap does nothing on an Apple TV. Use
  [`focus_navigate`](api/methods/focus_navigate.md) to move focus.
- visionOS: a node's `bounds` are in its own scene's space, since a window floats in a room and has no
  fixed place on the screen. Boxes compare within one window only, and aren't points for
  `vision pinch`.
- A tvOS, watchOS or visionOS app that was running before accessibility went on answers its first read
  with no labels, and has them some 0.4 s later. So the first read after the helper turns accessibility
  on takes about 0.7 s longer there; later ones don't.

### iOS app order

The helper lists the apps on screen in RunningBoard's order, which doesn't say which is in front.
While two apps are on screen (an app switch under way, two apps side by side), the one that came on
screen last is taken to be in front (`sim_core::a11y::ios_ax::AppOrder`): its windows come first
among the apps', and it has the focus when no field is being edited and no alert is up. The order
is remembered per device by the process that keeps the helper (`simee serve`, `simee mcp`), across
`observe` and the feed; an app that leaves the screen is forgotten, so it is newest again when it
comes back. A one-shot `observe` has no history and keeps the helper's order. An app the same process
launched in the last 3 seconds is in front, whatever was read before: the app it replaces stays listed
for about a second. The helper lists the apps again after a slow read (a new app's accessibility server
takes about 4 s to load), so an app that left meanwhile isn't in the answer (#4849).

On an iPad SpringBoard says which app is focused (#4451, `sim_a11y::ios_windows`): the menu bar names
it, or, with the menu bar hidden, only its window has the window controls. That app is in front
whatever came on screen last, so a tap on a window behind changes the order in the next read, and an
app live beside it (Split View's other half) comes before the windows behind. The windows behind
keep the order in which they were last seen focused.

An iPad app in Windowed Apps, Split View or Stage Manager gives its tree from (0, 0) at its window's own
size. SpringBoard's switcher has a card with each window's box on screen, and every box of the app is
moved onto it (a window that isn't focused is drawn about 0.5% smaller, so its boxes are scaled too).
What the focused window covers, by the center of each node, is left out of the windows behind it (the
same app's too), as
AutoMobile leaves it out: `act` there answers `stale`. Limits:

- Windows of one app with the same size are told apart by what shows on their cards: the helper asks which
  window context is drawn at a few points of each. A window that can't be told (three of one size, two of
  them covered) is left out and `errors` says so.
- A window of an app that isn't drawn (closed to the switcher) is left out, on every iOS device.
- An app whose windows are parked at the screen's edges, as Home does in Windowed Apps, is left out without an error (#5929):
  the home screen is in front. The parked window's card stays an element of SpringBoard's window.
- What one background window covers of another stays in the frame.
- An app in Stage Manager's strip isn't running: only its card shows, a labeled group in SpringBoard's
  window.

Checked on an iPad Air 11-inch (M4) simulator, iOS 27.2: floating windows at each of the four
orientations, Split View and Stage Manager, with a press landing in each kind of window.

Seen on iPhone 17 simulators, iOS 26.5 and 27.2, automation off: a static Settings screen made no read
in 60 s; a tap through simee was a change; a tap and a home button press over HID
with nothing poked were caught by 1001 and 1021 (automation off sends no 4002 for touches; with it on,
`TouchEventsCompleted` came). In the first 20 to 45 s after a fresh boot the home screen really
changes (widgets fill in, SpringBoard's tree becomes readable, the clock's minute) and each is a change.

Settings' root screen is not idle on a freshly booted device (#2219). Seen on an iPhone 17
simulator, iOS 27.2: right after boot its "Optimizing Search and Siri" row updates about every 6 s,
and each update is a real change in the tree, so `watch` sends a diff for it while the screen looks
still. Settings > General stays idle. `watch` keeps sending every real change; there is no debounce
for progress-only rows (owner decision). An idle check (no pushes on a static screen, an idle-cost
measure) should use another screen, such as Settings > General. #2122's only idle measure so far is
Android's (`scripts/bench/ui-observe.sh`, idle pushes per minute on the Contacts new-contact form);
its iOS arm is still to come under #2122 and should idle on such a screen.

Seen on an iPhone 17 simulator, iOS 27.2, with automation mode turned on for the test only (spike
S4's tool) and off again afterward (`with_automation_on_the_settle_actions_settle_reads_and_dont_loop`
in `crates/sim-coresim/tests/axwatch_e2e.rs`). Every read was settled by the actions. The answers
carry the asked app's pid, and each settle counted at most one answer of each kind per app. A
static home screen and a static Settings screen each made no read in 20 s, so the answers and the
actions themselves don't start reads. After the launch, the reads stopped after 4 more, and after
a tap on General after 3 more. A settle whose apps had answered returned in 1 to 390 ms. The one
that took 856 ms was Settings still opening. At launch, Settings answered nothing, and the settle
still returned in 1 ms instead of waiting out the second: no action was accepted, or Settings
had no element yet. With automation
on, touches sent `TouchEventsCompleted` 4002s.

Watching has a cost on the device: a process that created a pid-0 `AXObserver` turns
ApplicationAccessibility and automation mode off when it exits, whoever turned them on (spike S4),
unless testmanagerd is running. An asserting simee puts them back afterward; a reporting one leaves
them to their owner ([Automation mode](#automation-mode-ios)).

## Automation mode (iOS)

Automation mode is the `AutomationEnabled` switch in the device's `com.apple.Accessibility` domain.
It belongs to the whole device, persists across reboots, and changes what every accessibility client
reads: it adds plain container nodes (Settings went from 134 to 167 nodes in spike S4), and apps answer
the settle actions only while it is on. Turning it on also turns `ApplicationAccessibilityEnabled` on;
turning it off turns both off.

simee reports it on every frame and, on `observe` and `watch`, asserts it by default (#2228):

- The iOS helper's observe and settle answers say whether it was on at the read (`automation`), and
  `sim_coresim::AxServer::automation` holds the last answer. Every iOS observe and diff frame
  carries it; Android frames never do. A diff that changes nothing else but `automation` is still
  sent. A receiver that compares trees across a change of `automation` sees containers come and go
  that aren't a change to the screen.
- A reporting reader never writes the switches, when it stops or at any other time. One that
  watched (or settled with automation mode on) still turns both off by exiting while testmanagerd
  isn't running (above); simee leaves that alone, because the value it last read may already be
  stale (another client's session may have ended since), and only the client that turned them on
  knows what they should be. A reader that only read changes nothing by exiting.
- Asserting it is the default: an `observe` or `watch` that leaves `automation` out, or passes
  `assert` (`--automation assert` in the CLI; `sim_coresim::AxServer::start_with` with
  `AutomationMode::Assert`, or `AxServer::assert_automation` on a helper that reports). The setting
  is device-wide: XCUITest runners and other accessibility clients see it while simee asserts.
  The device's helper in that process asserts from then until it stops: `observe_stop`, the
  server's shutdown, a one-shot call's end, or a helper that failed and was started again
  (reporting, unless it asserted, its default gave way, or the call that restarted it asks). A watch that joins a running
  feed asserts on its first call, not on each poll. Left out, the assert gives way: where another
  simee process holds the device's assert (automation mode is on then), the runtime can't set it,
  or there is no state directory for the marker, the call reports instead of failing; `assert`
  answers that as an error. The default starts the helper reporting and then asserts on it, so
  giving way costs one helper launch, not two. A helper that gave way to another process asks
  again when that process lets go: the next default `observe` or change the watch feed reads that
  finds automation mode off takes the mode, and an idle feed asks every 2 s (the holder's switches
  going back don't wake the watch), so its next diff carries `automation: true`. Asking looks at
  the device's marker before the helper: while the holder holds it, that is all it costs, and the
  switches are read only once the marker is gone, so they are never the holder's. A marker whose
  owner is gone is undone and the mode taken; one that can't be undone isn't asked about again. An
  owner counts as gone when this user can't see its process, so a marker written by another user
  or host sharing the state directory is undone too (the state directory is per user). Seen on an
  iPhone 17 Pro simulator, iOS 27.2, 2026-12-08: a reporting helper still read every window after
  the holder put the switches back, so the read's `automation`, not its windows, tells. A helper restarted by an `automation: "off"` call keeps asserting as the default
  does, giving way rather than failing `busy`. `automation: "off"`
  (`--automation off`; `report` is its older name) uses the helper as it is. simee records both switches, writes a marker
  (`<state dir>/ios-automation/<UDID>.json`, written whole and read, replaced and removed only under
  `<UDID>.lock`), turns automation mode on, and turns it on again before any read or settle that
  finds it off. When the reader stops, simee puts the switches back after the reader has exited, so
  an observer's exit reset can't undo it, and retries once; a SIGKILLed reader is put back the same
  way. The switches go back to what they were, unless something turned automation mode off during
  the assert: then both go off (below).
- The marker names its owner by pid and start time, so a pid reused after simee died doesn't hold
  the device. A restore that fails twice releases the marker (owner 0) instead of holding the device
  for the rest of a long-lived process; the next start on that device, a reporting one included,
  puts the recorded switches back and removes it.
- If simee itself dies, the reader restores when its stdin closes and, once that restore took,
  removes the marker, so no later start replays it over a client that has turned automation mode
  on since. Only a marker whose restore didn't happen (the reader was SIGKILLed too, or its restore
  failed) is replayed by the next start. A reader that watched may still turn both switches off by
  exiting after its own restore (without testmanagerd): off is what the device is left at then.

The reader runs its main thread's run loop: that is where libAccessibility hears that another
process changed the switches. Without it, the reader kept answering the value it last saw, and an
assert didn't notice a runner's end turning automation mode off.

Seen on an iPhone 17 simulator, iOS 27.2, 2026-12-06 (`crates/sim-coresim/tests/axautomation_e2e.rs`):
an assert from each of off, ApplicationAccessibility only, and on came back to the same switches
after a watch; so did a SIGKILLed asserting reader. A simee process killed while asserting left its
reader to restore ApplicationAccessibility only and remove the marker, and the next start replayed
nothing over automation mode turned on afterward; a marker whose reader was SIGKILLed too was
undone by the next start. A watching reporter that last read on left the assert's restored off
alone. An assert that started at on and saw it turned off mid-assert left both off.

### An assert that outlives a runner's session

An assert that starts while an XCUITest runner's session holds automation mode on records the prior
as on. If that session ends during the assert (its end turns both switches off; the reader turns
automation mode on again at its next read), restoring "on" would leave automation mode on with no
runner, across reboots. So the reader records that something turned automation mode off while it
asserted (it had to turn it on again, or finds it off when simee stops), and simee then restores
both switches off, which is what the runner's end left. A session still running when simee stops
gets its on back, and turns both off itself when it ends. If simee and its reader both die (SIGKILL)
after such a session ended, the replayed marker still says on: that case isn't handled.

### Coexisting with XCUITest runners

| Client | What it does to the switches | What simee does |
| --- | --- | --- |
| An XCUITest runner (AutoMobile's runner, Maestro's driver, `xcodebuild test`) | Turns automation mode on while its session runs and both switches off when the session ends, whatever was there before. | Reports the change on the next frame. Asserting, it turns automation mode on again at the next read or settle. |
| testmanagerd (started by the first runner, stays running) | While it runs, an observer's exit resets nothing. | Nothing to undo; the restore finds the switches as they should be. |
| simee's own watching reader, without testmanagerd | Its exit turns both switches off, even by SIGKILL. | Asserting, restores them after the exit (above). Reporting, leaves them off. |
| A second simee process asserting on the same device | Would restore its own prior while the first still asserts. | Refused: `busy: automation mode on <UDID> is asserted by simee process <pid>`. Reporting alongside an assert is allowed. |

Seen on iOS 27.2 with Maestro 1.41: a runner's session turned automation mode on and both
switches off at its end; Maestro's `hierarchy` worked while simee's reader watched and asserted,
and a flow kept working when another observer process exited in the middle of it; and an assert
that a runner's end turned off was on again, on the device, at simee's next read, and went back
off when simee stopped. A runner
that starts while simee asserts and is still running when simee stops has automation mode put back to
simee's prior value under it; a runner turns it on again for its next session. AutoMobile's own
XCUITest runner hasn't been tried.

## Versioning

Every frame carries `wire`. Within version 1, changes are additive only: a new field, a new window
kind, a new `native` field, a new action name, a new error code. A receiver ignores fields it doesn't
know (they aren't hashed). Renaming, removing or changing the meaning of a field is version 2.

## Example: an observe frame

```json
{
  "wire": 1,
  "frame": "observe",
  "platform": "android",
  "device": "emulator-5554",
  "epoch": "9c41e07a5b2d3f18",
  "seq": 42,
  "captured_ns": 918273645501234,
  "device_uptime_ms": 183402,
  "source": "uiautomation",
  "read_ms": 18,
  "displays": [{ "id": 0, "width": 1080, "height": 2400, "scale": 2.625, "rotation": 0 }],
  "focus": { "window": 12, "node": "ffffffff0000002a" },
  "windows": [
    {
      "id": 12,
      "kind": "app",
      "pid": 4211,
      "app": "com.example.notes",
      "bounds": { "x": 0, "y": 0, "width": 1080, "height": 2400 },
      "display": 0,
      "layer": 1,
      "active": true,
      "focused": true,
      "title": "Notes",
      "pip": false,
      "hash": "d580262fb682175d",
      "root": {
        "key": "ffffffff00000011",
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
            "key": "ffffffff0000002a",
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
              "text": "Groceries",
              "flags": ["clickable", "focusable", "focused", "enabled", "editable", "visible_to_user"],
              "input_type": 16385
            },
            "children": []
          }
        ]
      }
    }
  ]
}
```

## Example: a watch answer with one diff

The user types one more letter into the title field above.

```json
{
  "cursor": "3:43",
  "frames": [
    {
      "wire": 1,
      "frame": "diff",
      "epoch": "9c41e07a5b2d3f18",
      "seq": 43,
      "base_seq": 42,
      "captured_ns": 918273912007311,
      "device_uptime_ms": 183669,
      "read_ms": 11,
      "windows": {
        "added": [],
        "removed": [],
        "changed": [
          {
            "id": 12,
            "hash": "67a307dec644e67d",
            "ops": [
              {
                "op": "update",
                "key": "ffffffff0000002a",
                "node": {
                  "role": "text_field",
                  "label": null, "value": "Groceriess", "hint": "Title", "identifier": "com.example.notes:id/title",
                  "bounds": { "x": 42, "y": 210, "width": 996, "height": 147 },
                  "enabled": true, "focusable": true, "focused": true, "selected": false,
                  "checked": null, "heading": false,
                  "actions": ["focus", "click", "set_text"],
                  "native": {
                    "class": "android.widget.EditText",
                    "resource-id": "com.example.notes:id/title",
                    "package": "com.example.notes",
                    "text": "Groceriess",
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
  ]
}
```

## Mapping to AutoMobile's node fields

CtrlProxy parity, the checked field mapping and the AutoMobile-side changes are in [AutoMobile on simee's observe and watch](automobile-observe.md).

AutoMobile's `ViewHierarchyNode` (its `src/models/ViewHierarchyResult.ts`) is flat on Android and
nests attributes under `$` from iOS CtrlProxy; its booleans arrive as the strings `"true"` and
`"false"`. A converter from this format fills it so:

| AutoMobile | From this format |
| --- | --- |
| `text` | Android: `native.text`. iOS: `label`, for every element (text fields included) |
| `content-desc` | Android: `native.desc` |
| `value` | `value` |
| `resource-id` | `identifier` |
| `class` | Android: `native.class`. iOS: a UIKit class name derived from `role` (`UIButton`, `UILabel`, `UITextField`) |
| `hint-text` | `hint` |
| `bounds` | `{left, top, right, bottom}` from `bounds`; on iOS divided by the window's display's `scale` to give points, then truncated toward zero to whole points as AutoMobile's runner does; on Android left in pixels |
| `clickable` | `"true"` when `actions` holds `click` or `native.flags` holds `clickable` |
| `enabled`, `focusable`, `selected`, `checked` | `"true"` when true; false and null leave the field out, except Android's `enabled` (only `"false"` is written) and `checked` (`"true"` or `"false"` when checkable); iOS leaves out `enabled` and `focusable` |
| `checkable` | `"true"` when `checked` isn't null |
| `scrollable` | `"true"` when `native.flags` holds `scrollable` or an action starts with `scroll` |
| `heading` | `"true"` when `heading` is true |
| `pane-title` | `native.pane_title` |
| `actions` | `actions` |
| `node` | `children`, converted the same way |
| `displayId` | the window's `display` |

AutoMobile's window info (`ViewHierarchyWindowInfo`) takes `id`, `layer` (its `windowLayer`),
`focused` (`isFocused`), `display` and the window's `kind` and `app`. AutoMobile's own bounds are
pixels on Android and points on iOS, so only iOS divides by the scale.

## The Android reader protocol (first cut)

How simee reaches the Android reader: `crates/sim-android/native/SimeeUi.java` (the server),
`crates/sim-android/src/ui.rs` (the client) and `crates/sim-a11y/src/wire.rs` (the frames, the
hash and the receiver). The frames on this socket are the v1 frames above; only the transport and the
reader's own replies are internal.

- Transport: the abstract socket `simee-ui`, reached over simee's own adb client on a device simee's emu
  runs, else by `adb forward tcp:0 localabstract:simee-ui`.
  A frame is a 4-byte big-endian length and that many bytes of UTF-8 JSON, both ways; a client
  refuses a frame over 64 MiB.
- Requests: `{"op": "observe" | "watch" | "unwatch" | "ping" | "release"}`, and the actions
  (#2115): `{"op": "act", "window", "key", "action", "bundle": [{key, type, value}]}`, the
  arguments as the `Bundle` entries the framework reads (`type` `chars`, `string`, `int`, `float`
  or `bool`), and `{"op": "global", "action", "id"}` with `AccessibilityService`'s action id. A
  request is at most 1 MiB.
- `{"op": "frame", "epoch", "seq"}` (#4470) asks whether an observe frame is still the screen: the answer is
  `frame {current, epoch, seq}` with the reader's own `epoch` and its newest `seq`. `current` is true when `epoch` is the reader's,
  `seq` was sent, and no content-changing accessibility event (`TYPE_WINDOW_CONTENT_CHANGED`, `TYPE_WINDOW_STATE_CHANGED`,
  `TYPE_WINDOWS_CHANGED`, `TYPE_VIEW_TEXT_CHANGED`, `TYPE_VIEW_SCROLLED`: AutoMobile's `advancesFrameContext`) arrived since that read
  began. The reader counts them whether or not anyone watches, and a read ended by a change that began during it is stale from the start.
  A watch's re-read that finds the screen identical (so no diff is sent) makes the frame the watchers hold current again when no event
  arrived since that read began, and so does the read a joining watcher causes: the held `seq` is vouched for rather than a new one sent,
  because a diff for it would have to be applied by every watcher. A `view` or `display` watch, which drops a reader diff
  that changes nothing its view shows, still moves its watcher to that read: the feed keeps a diff with no changes (`windows` all
  empty, the new `seq`, `base_seq` the held one; the reads since merged into one) and gives it with the next answer, the next diff or
  a blocked `watch`'s timeout, never ending the wait (the reader's reads are 250 ms apart at the least, so a busy screen outside the
  view would otherwise wake the caller each time); its held frame takes the new `seq` at once, so a new watch is not given a stale one. The first watcher, or a lone
  one that resyncs, has a read scheduled when an event came during its join read, which the listener did not schedule
  one for (it skips events while no one watches).
  A tap or swipe's `frame` parameter is judged by it ([Around an action](api.md#around-an-action-wait_settled-retry_if_no_change-system_alerts-system_alert_policy-frame)).
- Answers: v1 observe and diff frames, told apart by `frame`, and the reader's own replies, told
  apart by `t`: `pong {up}`, `frame {current, epoch, seq}`, `unwatched`, `released`, `acted {accepted, offered?}` (to `act` and
  `global`), `event {type, package?, class?, text, description?, uptime_ms, notification, ids?}` (to
  watchers, as transient UI happens, [UI events](#ui-events); `type` is `notification_state_changed`,
  `announcement` or `live_region`), and `error {code, msg}` with `code` `busy` (another UiAutomation client holds the
  connection), `extract`, `timeout` (the watch thread didn't take a `watch`), `stale` (to `act`:
  the window or key is gone) or `bad_request`.
- The server fills every envelope field but the two only the host knows: the client stamps `device`
  (the emulator's serial) on each observe frame and `captured_ns` (`sim_hostclock::mono_ns()` when the
  frame arrived) on each observe and diff frame.
- `epoch` is 16 random hex digits the server picks when it starts; `seq` counts every read the
  process makes, so the reads a client sees can skip numbers.
- The server builds each node's and window's fields once and takes both the JSON it writes and the
  hash from them, so a window's `hash` is over exactly what is sent; `wire::window_hash` is the same
  hash in Rust.
- A diff sends a changed window as ops (adds and updates in pre-order, then one `remove` per removed
  subtree), or whole in `added` when it has more than 16 ops and more than half its nodes. `order` is
  sent whenever it changed or a window was added, sent whole or removed.
- The first `watch` answer is a whole observe frame; diffs follow. When a second client starts
  watching, the server reads again, sends the others a diff to that read, and sends the newcomer the
  read whole. `watch`, `unwatch` and a disconnect are handled on the server's watch thread, in order
  with its reads, so nothing follows `unwatched`. A client 16 diffs behind has them dropped and gets a
  whole frame once it reads again.
- A window on a display the reader can't describe (gone, or its reflection threw) is left out with
  that display; the other displays and their windows stay.
- The client keeps a `wire::Frame` and checks every whole frame as a diff's result is checked: its
  hashes, and that its focus and windows name what it holds and lists (steps 6 and 8). `Watch::next`
  gives either a diff, already applied, or a reset: a whole frame of another read that replaced what
  it held. The read it holds, resent (a resync on an unchanged screen, which carries the newer
  read's `device_uptime_ms` and `read_ms`), isn't a change and isn't reported. A diff the receiver
  refuses ([Applying a diff](#applying-a-diff)) makes it send `watch` again and skip diffs until the
  whole frame, which comes back as a reset; so does a whole frame the server sends on its own. A
  refused diff right after a reset ends the watch with an error.
- Debounce: as in [Debounce](#debounce) (`QUICK_MS` 5, `ANIMATION_MS` 100, `INTERVAL_MS` 250). Its
  structural hash is the window hash with every `bounds` left out, over the whole screen.

## Gaps in the first cut

Where the code and this spec still differ, or the spec leaves a choice open.

1. Window `kind` is never `status_bar` on Android: it can't come from the window type alone, and the
   rule is undecided. `alert` comes from the dialog's resource ids ([Windows](#windows)), so a
   dialog drawn without them (a Compose `AlertDialog`, or Chrome's own first-run notifications
dialog, `com.android.chrome:id/modal_dialog_view`, seen on API 36) is still `app`. A window type a later Android
   adds reads as `system`.
2. An Android window's `pid` is always null: AccessibilityWindowInfo doesn't give one.
3. Accessibility focus is the envelope's `a11y_focus` (#4469), derived on the host from the nodes
   that list `accessibility_focused` in `native.flags`; `focus` stays input focus.
4. The reader reads to AutoMobile's depth of 100 below a window's root (#4463; it stopped at 56
   while the receiver parsed with serde_json's nesting limit of 128), and the receiver parses
   frames that deep: `wire::parse_json` lifts the limit after a scan caps nesting at 232 levels, and
   the API client reads answers with it. A client that parses an `observe` or `a11y_tree` answer
   with serde_json's default limit, or a JSON parser with a similar one, can't read a tree more than
   about 60 levels deep.
5. The reader pushes on a socket and the API layer (`crates/sim-api-engine/src/observe.rs`, #2121) turns
   that into the cursor feed and the [error codes](#errors). A `busy` is told apart by the reader's
   message text, not a code it sends: the client reports the server's start failure as text.
   `not_built` is decided at the reader's start only: a connect or first frame that fails after
   the server started keeps its own code (#2173).
6. iOS (#2180, #2430): an iPhone's interface stays in the orientation of its last landscape app
   when the device is turned upside down (SpringBoard keeps it), so `rotation` follows the screen's
   own orientation, not the device's.
   `layer` is the window's place
   by kind, not its window level, and a window is never `status_bar` or `overlay`. A read whose
   process failed (an app or SpringBoard whose accessibility server isn't loaded yet) is read again
   at the next trigger, or by the watch's retry (0.5 s backing off to 4 s, for at most 30 s from
the read in which a process first failed; one that first fails later starts the 30 s again, while one that answers once and fails again does not). Until
   then the watch keeps that process's last good windows, at its process's place among the others
   (`sim_core::a11y::watch::keep_failed`), so a failed read is not reported as the app's windows
   going away and coming back; `observe` leaves them out, and says them in the frame's `errors`, as does
   every diff in which the list changed.
7. The reader has five ops (`observe`, `watch`, `unwatch`, `ping`, `release`). Decided for iOS
   (#2429): `act` runs the accessibility helper's actions (`AXUIElementPerformAction` on the element
   the call's own read found) and simee's HID input where UIKit has none ([Actions on
   iOS](#actions-on-ios)); an element AX refuses is tapped for `click` and `focus`, and the
   simee-installed XCTest runner (#2458) is not a fallback yet. Custom actions aren't listed in a
   node's `actions` (reading them for every node would slow every read): `act` with `custom:<name>`
   answers the names. `global_action` is `home`, `recents`,
   `notifications` and `quick_settings`. `hit_test` reads an observe frame, so it works
   on iOS as it does on Android.
