# Presentation mode: the device canvas alone

Issue #842. The owner's request (2026-11-29): a mode "where all the tools and options go away
except for basic controls, and even those have an option to be hidden. this means the entire
window just shows device in rendering canvas, potentially multiple in split screen".

This note looks at what the desktop window draws today (`desktop/src`, at `69f444a3`), what a
presentation mode would take away and keep, how input and the way out work, what Rune (pinned at
`e9233e3`) offers for full screen and bare windows, and ends with a phased plan and the questions
only the owner can answer. Splitting the canvas is #843's research; this note defines only what
presentation needs from it.

## Recommendation in short

- **One per-window switch, ⌘⌥P** (View › Presentation Mode, the palette's "Presentation mode"),
  in the main window and in each pop-out. It hides the device list, the right sidebar (and the
  resource panel), the stage's toolbar and docked toggles, the status line and the screenshot
  previews. What is left is the stage's background, the device's screen with its 24-point
  edge-gesture band, and, unless hidden, a strip of basic controls under the device.
- **Basic controls** are the device's navigation buttons, rotate, the form factor's own inputs
  (crown, D-pad, hinge, head turns) and screenshot, filtered from the toolbar's list
  (`controls::for_device`). "Hide Controls" (⌘⌥⇧P, or the strip's own button) leaves only the
  device. Input reaches the device exactly as it does now: the screen element doesn't change.
- **Leaving**: ⌘⌥P again, the View menu, the palette, or the context menu on the background.
  Escape stays the device's key (it is HID Escape today). The window fits the device with no
  padding beyond the edge band, and full screen (⌃⌘F, Rune's `Tx::set_full_screen`) is a separate
  choice that combines with it.
- **Multiple devices** come from #843's split canvas: presentation hides the chrome around
  whatever the canvas holds and asks the canvas for a fitted size and its panes' rects; it owns
  no layout of its own.

## What the window draws today

The headless renders below are from this worktree's debug build (`cd desktop && cargo run --
--snap <file> --scene <scene>`); see [Evidence](#evidence) for the files.

The view is a chain: `admission::view` (the admission sheet) wraps `shot_preview::view` (the
screenshot thumbnails), which wraps `view::view` ([`view.rs`](../../desktop/src/view.rs):14).
`view::view` builds the three columns through `panes::layout`
([`panes.rs`](../../desktop/src/panes.rs):388) and then stacks the overlays on the root: the
toolbar's overflow menu, the sidebar's tab menu, the sort menu, the device actions menu and its
confirmations, the New device sheet, the Tools pane's Customize popover and the palette
(`view.rs`:31-57).

| Part | Where it comes from | In presentation |
| --- | --- | --- |
| Device list (left pane) with its search, groups, Resources toggle | `view::sidebar` (`view.rs`:283), placed by `panes::layout` (`panes.rs`:393-396) while `panes::shown(s, Side::Sidebar)` | hidden |
| Right sidebar: tab bar and one pane (Tools, Logs, Network, Storage, Processes, Preferences, Database, Certificates, Memory, Camera), or the resource panel in its place | `sidebar::panel` (`view.rs`:21), `resources::inspector` (`panes.rs`:398-402) | hidden; its panes stop loading (they load only while on screen, docs/desktop.md "Loading") |
| Stage top area: the device's title and actions menu, Boot or the job, the device's buttons, Logs, 3D toggle, face on, flip, the … overflow | `panes::stage_bar` (`panes.rs`:438), `view::stage` (`view.rs`:538-553), `Toolbar::of` (`view.rs`:153) | hidden; a few of its buttons move to the basic controls strip |
| The panes' toggles docked on the stage's edge while a pane is closed | `panes::stage_bar` (`panes.rs`:443-448) | hidden |
| Every column's 40-point top area under the transparent titlebar, with the traffic lights at (16, 13) | `panes::TITLE_H`, `TRAFFIC_LIGHTS`, `CHROME` (`panes.rs`:119-129) | the band goes; the traffic lights can't (see [Rune](#what-rune-offers-and-what-it-lacks)) |
| Status line and the narrow-window note under the device | `view::stage` (`view.rs`:569-575) | hidden; errors show as a short-lived pill (below) |
| Stage gutters: 16 points each side, 4 above, 16 below, and a 12-point gap | `stage-body` (`view.rs`:558) | gone |
| The edge band: 24 points of stage round a screen that takes edge gestures | `bezel::BAND` (`bezel.rs`:23), applied in `view::screen` (`view.rs`:684-696); TVs, Vision Pro, XR and cars have none (`controls::bezel`, `controls.rs`:142) | kept: it is how home, back and Notification Center are reached by pointer |
| Framerate HUD over the stage's top-left | `hud::main_overlay` (`hud.rs`:236), toggled by ⌘⌥F | follows its own switch (off by default); ⌘⌥F still works |
| Screenshot previews sliding into the bottom-right corner | `shot_preview::view` (`shot_preview.rs`:578) | suppressed: the shot is still saved; a recording shouldn't show them |
| Menus, sheets, palette, confirmations | the overlays above | still open when asked for: they are modal and the user asked |
| macOS menu bar's View menu (Show/Hide Device List, Panel, Resources, Logs, Network, Frame Rate) | `panes::menu` (`panes.rs`:685) | gains Presentation Mode and Hide Controls, checked while on; in full screen the system hides the menu bar until the pointer reaches the top |

The window opens 1340 by 870 points (`main.rs`:1859) with a live minimum of 420 by 560
(`panes::MIN_WINDOW`, `panes.rs`:111). A device's fitted window is `CHROME_W` of panes and gutters
plus the screen at `android::SCREEN_POINTS` tall plus `FIT_CHROME_H` of toolbar and status,
plus the edge band and, in 3D, the body's bleed (`fit_window_for`, `main.rs`:1623). A pop-out is
the same screen with 32 points across and the toolbar's 40 plus gaps and status line down
(`popout::fit`, [`popout.rs`](../../desktop/src/popout.rs):64), and has its own toolbar, status line, HUD and
optional sidebar (`popout::view`, `popout.rs`:910).

`Settings::hidden_tools` ([`settings.rs`](../../desktop/src/settings.rs):86, "Toolbar controls
left out, by key") is in the settings file but nothing reads it yet: it is the natural home for
a user's choice of which basic controls a presentation keeps.

## What presentation hides and keeps

Presentation is a view of the same window, not a new window: the state (`State`, `main.rs`:159),
the device connections, the API socket the window serves and the panes' own settings are
untouched, so leaving it puts back exactly what was there. It is one field on the window's
state, read in three places:

1. `panes::layout` leaves out both panes and gives the stage the window
   (`panes::shown` answers false for both sides while presenting, so every pane's poll also
   stops asking for data, as a hidden pane does now).
2. `view::stage` leaves out `stage_bar` and the status rows, drops the gutters, and puts the
   basic controls strip under the device's box (or nothing).
3. `shot_preview::view` draws no thumbnails.

The stage's background stays the theme's `bg`, which is also what the 3D scene clears to
(`scene::background`, `scene/mod.rs`:620), so the flat and 3D views match. A black background
(the device's own black bezel color, what Simulator.app and QuickTime show) is the one option
worth adding; a transparent window is not possible today (below).

### The status line while presenting

Hiding the status line hides errors: a button that can't act on this device, a failed
screenshot, a stopped emulator. Those go to a small pill over the bottom of the canvas that
fades after 4 seconds (instantly under reduced motion), the same text the status line would
carry. A device that stops still shows the existing placeholder ("Boot a device to see its
screen", `view::placeholder`, `view.rs`:581) in the canvas, so the presenter sees it.

## Basic controls

The toolbar's controls come from one function, `controls::for_device`
([`controls.rs`](../../desktop/src/controls.rs):32), per platform and form factor
(docs/desktop.md's table). Presentation filters that list by action rather than keeping a second
table, so a new control gets a presentation decision in one place:

| Kept (the device's own hardware and what a demo needs) | Left out (window and session management) |
| --- | --- |
| `Action::Button(_)`: Home, Lock/Power, Side, Back, Recents, Menu, TV, the D-pad and Select | `Action::Shutdown` (Shut Down) |
| `Action::Rotate` | `Action::ToggleAppearance` (it is a setting, in the Tools pane too) |
| `Action::Rotary(_)`: the crown and the Wear OS rotary | `Action::ToggleCarPlay` (a second screen: the canvas would change under the audience) |
| `Action::Fold(_)`: the hinge postures of foldables and the iPhone Duo (the fold is usually the point of the demo) | `Action::ToggleStylus` |
| `Action::Xr(_)`: look left, recenter, look right | Logs, the 3D toggle, face on, flip (keys still work: ⌘3, ⌘0, ⌘F) |
| `Action::Screenshot` | the device's title and actions menu, Boot |

So an iPhone keeps Home, Lock, Rotate and Screenshot; an Android phone Back, Home, Recents, Power,
Rotate and Screenshot; an Apple Watch the crown press, side button and crown up and down; an
Android TV Back, Home, Power and the D-pad; a car head unit Back and Home.

**Volume.** `sim_core::hid::Button` has `VolumeUp` and `VolumeDown`
(`crates/sim-core/src/hid.rs`:17-18), but no toolbar shows them on either platform. They are a
basic control on a phone or tablet and belong in the toolbar first (its overflow menu takes
them when it's crowded), then in the strip by the rule above.

**The strip.** A single row of the kept buttons, centered under the device, on the stage's
background in a rounded pill a step lighter (the panes' tone, `panes::pane_fill`), the same
32-point buttons the toolbar uses. It takes its own row (about 44 points), which the fitted
window budgets, so it never covers the screen. It ends with one more button, "Hide controls", and
a right-click on it (or on the background) offers Leave Presentation, Hide Controls, Black
Background and Full Screen. Its buttons keep their labels and tooltips for screen readers.

**Hiding them.** Hide Controls (⌘⌥⇧P, the strip's last button, the View menu, the palette) removes
the strip and its row, and the window shrinks by the row's height when it was fitted. Nothing is
then drawn but the device: no hover reveal, because a reveal would show up in recordings the
moment the presenter's pointer crosses the window. The way back is a key, a menu or the context
menu (next section). The choice is kept per window.

Hover-revealed controls (QuickTime's and the stock Android emulator's floating toolbar style)
were considered and set aside as the default: they cover the screen when they appear, a pointer
that is mid-demo over the device keeps them up, and they show in recordings. They could be a
third setting later (Shown / On hover / Hidden) if the owner wants them.

## Input, and the way out

**Input is unchanged.** The device's screen element (`view::screen`, `view.rs`:622) is the same
element in presentation: its `on_drag` maps points to device pixels by the element's own size,
so touches stay exact at any window size; `on_key` sends keystrokes (`device_key`,
`view.rs`:611); the wheel, pinch and stylus hover keep working; drags from the edge band come in
from that edge (`bezel::on_drag`). Entering presentation focuses the screen (`tx.focus`), so
typing goes to the device straight away. A press on the background outside the band moves the
window in windowed presentation (`.window_drag()`, as the top areas do now).

**Window shortcuts that still work** go through `on_key` (`main.rs`:1516) before the screen sees
a key, and all of them stay meaningful: ⌘S screenshot, ⌘3 and the 3D view's ⌘0 ⌘1 ⌘2 ⌘4 ⌘5 ⌘F
⌘[ ⌘], ⌘⌥F the HUD, ⌘⇧P the palette, ⌘⇧O pop out or back in, ⌘⇧H Home and ⌘L Lock. Showing a
pane (⌘⌥S, ⌘⌥I, ⌘⌥1…9, ⌘⌥L, ⌘⌥N, ⌘⌥R) while presenting leaves presentation first, so a
shortcut never does nothing.

**Why ⌘⌥P.** Every ⌘⌥ chord is the window's and never the device's (`keys::map`,
[`keys.rs`](../../desktop/src/keys.rs):29), so the toggle can't collide with something the
presenter types into the device; ⌘⌥P is free (the palette is ⌘⇧P, `palette.rs`:204), sits
with the other View chords (⌘⌥S, ⌘⌥I, ⌘⌥R, ⌘⌥F, `panes::ViewItem`, `panes.rs`:583), and is
Keynote's Play shortcut, which presenters already know. ⌘⌥⇧P hides and shows the controls.

**Escape stays the device's.** `keys::map` sends Escape to the device as HID Escape
(`keys.rs`:43): it dismisses a keyboard, closes a dialog, goes back in many apps. Taking it for
"leave presentation" would break that in the middle of a demo. Escape still closes the window's
own menus, sheets and palette first, as it does now (they handle it before the screen does). A
double Escape was considered (VS Code's Zen mode) and rejected for the same reason: two Escapes
are an ordinary thing to send a device.

**Other ways out**: the View menu's Presentation Mode (checked while on; reachable in full
screen by moving to the top edge); the palette (⌘⇧P), which gains "Presentation mode" and
"Hide controls" rows as panes and tools are rows today (`palette::Pick`, `palette.rs`:54); the
context menu on the background or the strip; and ⌘⇧O, which pops the device out to an ordinary
window. On entering, a hint pill ("⌘⌥P leaves presentation") shows for 3 seconds the first
time, then never again (`presentation_hint_seen` in the settings), so a recording made after
the first time starts clean.

## Windowed and full screen

They are separate choices that combine:

- **Windowed presentation** is the default: a window exactly the device's size, which can sit
  beside slides or an editor, be captured by window, and be moved by its background.
- **Full screen** (⌃⌘F, the green button, View › Enter Full Screen, or the strip's context menu)
  is the system's own: a new Space, the menu bar and traffic lights hidden until the pointer
  reaches the top. Combined with presentation, the device is centered at the largest size that
  fits, on the background color. Entering full screen doesn't turn on presentation and leaving
  presentation doesn't leave full screen; each has its own switch.

Presentation does not resize a full-screen window and does not refit a window the user sized
(the rule the 3D toggle follows: `fitted_to`, `main.rs`:236-243, refits only a window still at
its fitted size).

## The window fitting the device

A presenting window's fit is the screen at `android::SCREEN_POINTS` tall (a landscape tablet's or
TV's held to `MAX_WINDOW_W`, as now) plus:

- the edge band on each side where the device takes edge gestures, zero otherwise;
- the 3D bleed when the 3D view is on (`scene::bleed`), as `fit_window_for` budgets it now;
- the strip's row when controls show;
- in windowed presentation on macOS, a 28-point top band for the traffic lights, because they
  can't be hidden at run time (below). It is the background color and moves the window.

That is `fit_window_for` (`main.rs`:1623) with `chrome = 0` and a presentation `FIT_CHROME_H`;
the function already takes the panes as a delta, so the change is a parameter, not a copy. A
pop-out uses the same fit in place of `popout::fit`.

The fit can't be exact today in two cases, both Rune gaps:

1. **Small devices.** An Apple Watch's screen at 1.0x is about 200 by 240 points; the window's
   floor is 420 by 560 (`panes::MIN_WINDOW`), set once in `AppSpec::min_size` (`main.rs`:1859)
   and for pop-outs at open. A presenting window needs to lower its minimum while it presents
   and restore it after. Until then a watch sits centered in a 420-wide window.
2. **Keeping the shape on resize.** A user dragging the window's corner gets letterboxing: the
   screen keeps its aspect (`aspect_fit`) and the background fills the rest. AppKit's
   `contentAspectRatio` would keep the window itself in the device's shape; Rune has no way to
   ask for it.

## Device body and the 3D view

The flat view draws no device body: the "bezel" in `bezel.rs` is the 24-point edge-gesture band
in the stage color, not hardware. The body (`sim_body::body`, docs/desktop.md "What a body looks
like") is drawn only by the 3D view, so Simulator.app's "Show Device Bezels" maps to the 3D view
held face on: ⌘3 then ⌘0, the body in perspective with the live screen on its face.

Presentation keeps the 3D view working (its compositor, `scene::Scene`, is the main window's;
pop-outs are flat, `popout.rs`:933). One blocker: in the 3D view a drag on the drawn screen moves
nothing on the device yet (`scene::SCREEN_DRAG`, `scene/mod.rs`:62: "Touches on the 3D screen
come with #156"). A presentation with the device body is therefore display-only until #156
lands, and the plan below makes "Show Device Body" depend on it. With #156, a "Show Device Body"
switch in presentation would turn on the 3D view locked face on, with the camera keys still
available for a turn-the-device moment.

## Persistence

Per window, as the panes, the sidebar's pane and the HUD are now (docs/desktop.md "Panes and
settings"): a `presentation` object in the settings file for the main window (`controls`:
shown or hidden, `background`: stage or black, `hint_seen`) and `popout_presentation` by UDID or
AVD name for pop-outs, next to `popout_frame_rate`.

Whether presentation itself (on or off) is restored at launch is an open question. The proposal
is not to restore it: a window that opens with no device list, no toolbar and no visible way
back is the worst first impression for someone who forgot they left it on. `--present` (below)
is the way to start in it on purpose.

## Pop-outs

Each pop-out presents on its own, with the same switch, strip, fit and shortcuts; its menu bar
and keys already act on its own window only (docs/desktop.md "Pop-out windows"). The pop-out's
toolbar (`popout::view`, `popout.rs`:917-945) and status line hide as the main window's do. The
natural "present one device" flow is then: pop it out (⌘⇧O), present it (⌘⌥P), and keep the main
window with its tools on another display.

## Starting in presentation

The desktop is its own binary (`desktop/`), started by `cargo run`, `simee.app` or a script;
there is no `simee desktop` subcommand in `apps/simee`. Starting in presentation follows the
existing environment switches, `SIMEE_DEVICE` (`main.rs`:544) and `SIMEE_VIEW=3d`
(`scene/mod.rs`:127):

- `SIMEE_PRESENT=1` (or `controls=hidden`, `full-screen`) starts the main window presenting the
  selected device;
- `--present` on the desktop binary does the same; `rune_args` (`main.rs`:990) passes the
  arguments to Rune, so simee strips its own first.

A `simee desktop [--device X] [--present]` launcher and an API method that switches a running
window into presentation are later work: the window serves the API on its own socket
(`State::socket`), but that table is `sim-api`'s device methods, and a window-level method would
be the first of its kind.

## Several devices: the interface to #843

#843 researches splitting the canvas horizontally and vertically (Rex and iTerm2 conventions,
focus, resizing, broadcast input). Presentation should not grow its own layout. It needs four
things from the split canvas:

1. **The canvas as one element** that `view::stage` places, holding one pane or a split tree,
   so presentation hides the chrome around it without knowing how many devices are inside.
2. **A fitted size**: given the panes' devices and the tree, the content size that shows each
   screen at its fitted height with no gutter but a hairline divider, so a presenting window fits
   two phones side by side as it fits one.
3. **Per-pane chrome on a switch**: each pane's title, focus ring and close button hidden while
   presenting, and each pane's basic controls strip shown or hidden with the window's setting.
4. **Which pane takes keys**: in presentation the focus ring would show in a recording, so the
   focused pane is the one last pressed, with no ring; the strip's buttons act on their own pane.

Until #843 lands, presentation shows the one selected device; its fit and strip are written for
a list of panes of length one so the split doesn't change their shape.

## Screen recording and demos

- The window draws nothing over the device but what the presenter asked for, so a window
  capture (QuickTime's New Screen Recording on a window, `screencapture -l`, OBS's window
  source) records only the device and its strip.
- Device-side captures (⌘S, the API's screenshots, streams, WHIP) never contain window drawing,
  as the HUD's section already says, so presentation changes nothing for them.
- **Showing touches.** A recording of a pointer demo needs to show where the presenter touched:
  iOS's own "show touches" is a developer setting, Android's `show_touches` draws in the guest
  and appears in every capture. A window-drawn touch indicator (a translucent circle at each
  contact, fading on lift) shows in window recordings and not in device captures; it belongs in
  presentation as an option.
- **The pointer.** Rune has `Cursor::Hidden` (`crates/rune/src/input/cursor/os.rs`), so the
  pointer can hide over the canvas after a second still, and show again on the next move.
- The thumbnails and the status line are the two things that would otherwise appear in a
  recording uninvited; presentation suppresses both (above).

## Accessibility

- The strip's buttons are the toolbar's (labeled, with tooltips naming their shortcuts); the
  window's title becomes "Presenting iPhone 17" so VoiceOver names the mode.
- Tab and the arrow keys go to the device (`keys.rs`:42-49), so keyboard users leave through
  ⌘⌥P, the View menu or the palette, never through a focus trap.
- Reduced motion: no fades on entering, leaving, the hint or the error pill.
- The pill's text and the strip on the black background are checked for contrast as the list's
  selection is (`the_selection_highlight_has_accessible_contrast_in_light_and_dark`).

## What Rune offers, and what it lacks

At the pin (`e9233e3`):

| Need | Rune | Status |
| --- | --- | --- |
| Full screen on and off, and reading it | `Tx::toggle_full_screen`, `Tx::set_full_screen` (`crates/rune/src/el/tx.rs`:584-601), `Cx::is_full_screen` (`runtime/cx.rs`:433), a macOS transition state machine (`window/chrome/full_screen.rs`) | there |
| Resizing to a fit | `Tx::resize_window`, `resize_window_instant`, `center_window` (`tx.rs`:759-772) | there |
| Moving a chrome-less window | `.window_drag()` on any element, with `Chrome::drag_regions` | there |
| Hiding the pointer | `Cursor::Hidden` | there |
| Always on top (a presenter's device over slides) | `WindowHandle::set_always_on_top` (`window/handle.rs`:215) | there |
| Hiding the traffic lights in a windowed window, and putting them back | `Chrome` (`tooling.rs`:74) is set once, by `App::chrome` (`app.rs`:374) or a `WindowSpec` at open; no run-time change | **gap** |
| Lowering a window's minimum size while it presents | `WindowOptions::min_size` (`window/spec.rs`:270) at open only; no run-time setter | **gap** |
| Keeping a window's content aspect ratio as the user resizes it (AppKit `contentAspectRatio`) | none | **gap** |
| A transparent window around a device body (the device floating on the desktop) | `WindowOptions::transparent` at open only | gap, low priority |

Per the lane rules, the three gaps marked bold go to the orchestrator for anomalyco/rune issues
(with a linked simee tracking issue each); presentation works around them with the top band, a
centered watch and letterboxing until they land.

## Prior art

- **Simulator.app** draws the device with its bezel by default (Window › Show Device Bezels
  turns it off), and has scale presets (Physical Size, Point Accurate, Pixel Accurate, Fit
  Screen); the window has a title bar and the hardware buttons are on the bezel or in the
  Device menu, not a toolbar. Full screen shows the device centered on a dark background. There
  is no toolbar to hide, which is roughly the end state presentation reaches.
- **Android Studio's Running Devices** puts the device in a tool window with a toolbar of
  controls beside it; the tool window can float or become its own window, and the IDE's
  Presentation Mode, Distraction Free Mode and Zen Mode hide the IDE's chrome around the editor.
  The **stock emulator's** own window is a frameless device with a floating toolbar beside it
  and a setting for whether a frame is drawn round the device.
- **QuickTime Player** showing an iPhone over USB (New Movie Recording, the iPhone as camera)
  is the device screen alone in a window, with controls that appear on hover; it is what
  presenters reach for today, and why hover reveal shows up in recordings.
- **Keynote**: ⌥⌘P plays, Escape stops; the presenter display is separate from the audience's.
  Escape is free there because the audience view takes no typing, which isn't true of a device.
- **IDEs**: IntelliJ's Presentation Mode enlarges the editor and hides tool windows; VS Code's
  Zen Mode (⌘K Z) hides everything but the editor and leaves on Escape twice; Xcode has no
  presentation mode but hides its navigator, inspector and debug area with ⌘0, ⌘⌥0 and ⌘⇧Y,
  which is the shape simee's ⌘⌥S and ⌘⌥I already follow.
- **Terminals**: iTerm2's ⌘Return full screen and hidden tab bar, and its maximize-pane toggle
  (⌘⇧Return) that shows one split pane alone, are the conventions #843 builds on; a presented
  split is that toggle's opposite: every pane, no chrome.

## Implementation plan

Each issue is `area:desktop`. "Cloud-ready" means it can be built and checked with headless
scenes and `Runtime` tests on a Linux or cloud host; "needs-local" means a live macOS window is
needed to check it (full screen, live resize, recording).

| # | Issue title | Scope | Where it can run |
| --- | --- | --- | --- |
| 1 | desktop: presentation mode — the canvas alone, from ⌘⌥P, the View menu and the palette | The per-window switch; hide both panes, the stage bar, docked toggles, status line, gutters and previews; focus the screen on entering; pane shortcuts leave presentation first; error pill; first-time hint; scenes `present`, `present-android`, `present-watch`, `present-tv`; tests that touches map and keys reach the device | cloud-ready |
| 2 | desktop: presentation's basic controls strip, and Hide Controls (⌘⌥⇧P) | The action filter over `controls::for_device`, the strip under the device, its context menu, the hidden setting; scene `present-hidden`; tests per form factor | cloud-ready |
| 3 | desktop: a presenting window fits its device with no padding | `fit_window_for` with no panes and the strip's row; refit on entering, leaving and hiding controls only while at the fitted size; the macOS top band; pop-outs too | cloud-ready logic; needs-local to check live resizing |
| 4 | desktop: presentation in pop-out windows | The same switch, strip and fit in `popout::view`; `popout_presentation` in the settings | cloud-ready |
| 5 | desktop: start in presentation with `--present` or `SIMEE_PRESENT` | Parse and strip the flag before `rune_args`; settings `presentation` object (controls, background, hint seen), not restoring the switch itself | cloud-ready |
| 6 | desktop: volume up and down in the toolbar for phones and tablets | `Button::VolumeUp`/`VolumeDown` in `controls::for_device` on iOS and Android phones, tablets and foldables, so presentation's strip gets them by its rule | cloud-ready; needs-local to check the device reacts |
| 7 | desktop: presenting in full screen, the device centered on a black or stage background | ⌃⌘F and the context menu through `Tx::set_full_screen`, the background option, no refit while full screen | needs-local |
| 8 | desktop: show touches and hide the idle pointer while presenting | Window-drawn contact circles (not in device frames), `Cursor::Hidden` after a still second | cloud-ready logic; needs-local for a recording check |
| 9 | desktop: present with the device body (the 3D view face on) | "Show Device Body" in presentation turns the 3D view on held face on; blocked by #156 (touches on the 3D screen) | needs-local; after #156 |
| 10 | desktop: presenting a split canvas | Hide per-pane chrome, fit the split, focus without a ring, a strip per pane; after #843's canvas lands | cloud-ready; after #843 |
| R1 | anomalyco/rune: change a window's `Chrome` (traffic lights) at run time | For windowed presentation without the top band | upstream |
| R2 | anomalyco/rune: change a window's minimum and maximum size at run time | For a watch's exact fit | upstream |
| R3 | anomalyco/rune: keep a window's content aspect ratio on user resize | For no letterboxing | upstream |

Issues 1 to 5 make a usable presentation mode; 1 and 2 can be one PR if the strip is small.

## Questions for the owner

1. **Shortcut.** ⌘⌥P to present and ⌘⌥⇧P to hide controls, with Escape left to the device?
2. **Basic controls.** Is the kept set right (navigation, rotate, the form factor's own inputs,
   the hinge, screenshot; not shutdown, appearance, CarPlay, stylus)? Should volume join the
   toolbar (and so the strip)?
3. **Hidden controls.** Truly nothing, with the way back through keys and menus only (proposed),
   or a hover reveal too?
4. **Restoring.** Should a window that quit presenting open presenting next time, or only with
   `--present` (proposed)?
5. **Background.** The stage's dark color, black, or both as an option (proposed)?
6. **Full screen.** Separate from presentation (proposed), or does presenting imply full screen?
7. **Errors.** A short-lived pill over the canvas (proposed), or silent while presenting?
8. **Windowed top band.** Until Rune can hide the traffic lights, accept a 28-point band above
   the device, or let the lights sit over the device's top-left corner?

## Evidence

Headless renders from this worktree's debug build, 2026-11-29, M3 Max, macOS 26.6 (not
committed; they show the current window, which presentation would strip):

| Scene | What it shows | What presentation changes |
| --- | --- | --- |
| `demo` | The iPhone with both panes, the toolbar (title, Home, Lock, Rotate, Appearance, CarPlay, Screenshot, Shut Down, Logs, 3D) and the 40-point top areas | Every column but the stage goes; the device is about 40% of the window's width here |
| `panes-hidden` | The nearest thing today: both panes hidden, the stage toolbar and both docked toggles still across the top, the device under the top area with gutters round it | The top row and gutters go too, and the window shrinks to the device |
| `watch` | A round Wear OS screen in the same 1340-point window | The strip keeps Back, Home, Power, rotary up and down, Screenshot; the window can't shrink below 420 x 560 (the Rune min-size gap) |
| `hud-3d` | The 3D body face on with the framerate HUD in the stage's corner | The body view and the HUD keep their own switches; touches on the 3D screen wait for #156 |
| `android`, `screenshot` | The Android toolbar; the screenshot thumbnails in the corner | The Android strip; the thumbnails are suppressed |

Reproduce: `cd desktop && cargo run -- --snap /tmp/x.png --scene <scene>`.
