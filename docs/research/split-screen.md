# Split-screen devices in the desktop canvas (#843)

The owner's request (2026-11-29): "research split screen device handling (using rex/iterm
terminal defaults for splitting and managing screens horizontally and vertically)".

This note records the split-pane conventions of iTerm2 and Rex that simee should copy, with their
exact default shortcuts, checked against each tool's source or reference. It then describes how
the desktop draws one device today (`desktop/src`, at `8836f6b4`), proposes a split tree of
device panes in the stage's canvas, looks at what Rune (pinned at `e9233e3`) offers for it, and
ends with a phased plan and the questions only the owner can answer. Presentation mode is #842's
research (`docs/research/presentation-mode.md` on its branch). This note defines only the
interface the split canvas gives it.

## Recommendation in short

- **The stage's canvas holds a binary split tree of device panes.** Each split is horizontal or
  vertical and has a ratio, as in Rex (`rex split --split DIR --ratio PCT`) and iTerm2. One pane
  is today's window, so nothing changes until you split. The pure tree (layout, neighbours,
  resize, swap, balance, serialization) goes in `sim_core::split`, with unit tests. The desktop
  draws it.
- **Shortcuts follow the two terminals where they agree, and Rex where only Rex has a default:**
  ⌘D and ⇧⌘D split, ⌥⌘arrows move focus, ⌘] and ⌘[ cycle panes, ⇧⌘Return maximizes, ⌃⌘arrows
  move a divider, ⌥⇧⌘arrows swap, ⌘W closes a pane. Each is free in simee today, but three
  collide with what a device gets or the 3D view takes. The [conflicts](#conflicts-with-simee)
  section says how each is settled.
- **One pane has focus, and only it gets keys.** It is the "selected device" for the stage
  toolbar, the right sidebar, the HUD and the status line, so those keep working as they do
  today. A pointer press focuses a pane and still reaches its device. Broadcast (⇧⌘I) fans one
  pane's input out to a chosen set of panes, for farms of identical devices.
- **Each pane owns its device connection,** as a pop-out does (`popout::Popped`). A device is in
  at most one pane or pop-out. A pane nobody can see (behind a maximized pane, or in a hidden
  window) parks its stream through the same `set_visible` that #779 and #567 built. Each Android
  pane asks emu for frames at its own size. Beyond a live-pane cap, panes fall back to a low
  frame rate.

## Conventions to adopt

### iTerm2

The defaults below are read from iTerm2's menu definition, `sources/MainMenu/Base.lproj/MainMenu.xib`
at commit `b3010f0d41` (2026-11-14), each item's `keyEquivalent` and `keyEquivalentModifierMask`
(no mask means ⌘ alone, and a capital letter adds ⇧). The narrative comes from iTerm2's General
Usage page ("Cmd+Option+Arrow keys navigate among split panes"; "Cmd+] and Cmd+[ navigates among
split panes in order of use") and its Appearance preferences.

| Action (iTerm2's menu title) | Default |
| --- | --- |
| Split Vertically with Current Profile (side by side) | ⌘D |
| Split Horizontally with Current Profile (one above the other) | ⇧⌘D |
| Split Vertically… / Split Horizontally… (pick a profile) | ⌥⌘V / ⌥⌘H |
| Select Pane Left / Right / Above / Below | ⌥⌘← ⌥⌘→ ⌥⌘↑ ⌥⌘↓ |
| Next Pane / Previous Pane | ⌘] / ⌘[ |
| Next Peer / Previous Peer | ⌥⌘] / ⌥⌘[ |
| Maximize Active Pane (toggle) | ⇧⌘Return |
| Move Divider Up / Down / Left / Right | ⌃⌘↑ ⌃⌘↓ ⌃⌘← ⌃⌘→ |
| Arrange Split Panes Evenly | none |
| Close (the pane) | ⌘W |
| Close All Panes in Tab | ⌥⌘W |
| Broadcast Input to All Panes in All Tabs | ⇧⌘I |
| Broadcast Input to All Panes in Current Tab | ⌥⌘I |
| Toggle Broadcast Input to Current Session | ⌃⌥⇧⌘I |
| Move Session to Split Pane / Window / Tab | none |
| Swap With Split Pane Left / Right / Above / Below, Swap with Next / Previous Pane | key-binding actions with no default (`iTermKeyBindingAction.m`) |
| Lock Split Pane Width | none |

- **Dividers** are dragged. The General Usage page says only that panes resize by dragging the line
  between them.
- **Dimming** is an Appearance preference. "Dim inactive split panes" slightly dims every pane
  without keyboard focus, a "Dimming amount" slider sets how much, and an option dims only the
  text. "Show Background Pattern Indicator" stripes the panes that are receiving broadcast input.
- **Per-pane title bars** ("Show per-pane title bar with split panes") and per-pane status bars are
  options.

### Rex

There is no `rex` CLI on this Mac's `PATH` (only `/Applications/Rex.app`, which wasn't running),
so nothing was run against Rex, and none of the owner's panes were touched. The defaults below
come from Rex's own reference, `superlogical.com/rex/docs/reference/mac-actions.md` (each action's
id and default shortcut), its CLI and settings references, and its key-modes page. The action ids
match the strings in the installed app's binary (`pane.split.right`, `pane.zoom`, `pane.move.left`
and so on). The owner's `~/.config/rex/init.lua` only rebinds ⌘⌫, ⌘← and ⌘→ for the shell
(migrated from iTerm2), so the defaults are what the owner uses.

| Action (Rex id) | Default |
| --- | --- |
| Split Pane Right (`pane.split.right`) | ⌘D, ⇧⌘→ |
| Split Pane Down (`pane.split.down`) | ⇧⌘D, ⇧⌘↓ |
| Split Pane Left / Up (`pane.split.left`, `.up`) | ⇧⌘← / ⇧⌘↑ |
| Split Pane Best Fit (`pane.split.auto`) | ⌘Return |
| Focus Pane Left / Right / Up / Down (`pane.focus.*`) | ⌥⌘← ⌥⌘→ ⌥⌘↑ ⌥⌘↓ |
| Focus Next / Previous Pane (`pane.focus_next`, `_previous`) | ⌘] / ⌘[ |
| Navigate Back / Forward (pane history, any tab) | ⌥⌘[ / ⌥⌘] |
| Zoom Pane (`pane.zoom`: maximize and restore) | ⇧⌘Return |
| Move Pane Left / Right / Up / Down (`pane.move.*`: swap in that direction) | ⌥⇧⌘← ⌥⇧⌘→ ⌥⇧⌘↑ ⌥⇧⌘↓ |
| Float Pane (`pane.float`: out of the layout into a floating window) | ⌥⌘Return |
| Close Pane (`pane.close`) | ⌘W |
| Resize Pane, Balance Splits, Close Other Panes, Move Pane to New Tab | none |
| Show Next / Previous Tab | ⌃Tab, ⇧⌘] / ⌃⇧Tab, ⇧⌘[ |
| Go to Tab 1–9 | ⌘1 … ⌘9 |
| Change Session… | ⌘K |

- **The layout model** is a window (a tab) of blocks. A split is made against an anchor block:
  `rex split --split right|left|above|below --ratio PCT` (default 50, the new block's share), and
  `rex move BLOCK DIRECTION ANCHOR --ratio`, `rex swap A B`, `rex focus left|right|up|down|next|prev
  --wrap`, `rex zoom --on|--off`. "Zoom changes only how the block is displayed. It does not change
  the underlying window layout." A server refuses new panes past `--max-panes` (default 64).
- **Resizing** has no default keys. The docs' example binds a key mode (`client.mode.enter
  {name="resize"}`, then the arrows run `pane.resize {direction=…, amount=…}`, Escape leaves).
  Dividers drag.
- **Settings:** "Autobalance splits" evenly resizes a tab's panes when one opens or closes, "keeping
  dividers you drag". "Focus follows mouse". "Fade inactive panes" (surfaces, content, both or
  neither). "Highlight active pane edges", with a colour and an animation. A pane header shows
  always, on hover or never. A trackpad spread zooms a pane and a pinch restores it.
- **No broadcast.** Rex sends input to one block (`rex send -b`). There is no broadcast action.

### Where they agree, and what simee takes

iTerm2 and Rex share ⌘D, ⇧⌘D, ⌥⌘arrows, ⌘] ⌘[, ⇧⌘Return and ⌘W, so those are the core. Rex adds
directional splits, best fit, swap and float. iTerm2 adds divider keys, broadcast and dimming.

| simee action | Shortcut | From | Menu (View › Split) and palette |
| --- | --- | --- | --- |
| Split right (new pane beside the focused one) | ⌘D, ⇧⌘→ | both / Rex | Split Right |
| Split down (new pane below) | ⇧⌘D, ⇧⌘↓ | both / Rex | Split Down |
| Split left / up | ⇧⌘← / ⇧⌘↑ | Rex | Split Left, Split Up |
| Split best fit (across the focused pane's longer side) | ⌘Return | Rex | Split Best Fit |
| Focus the pane left / right / above / below | ⌥⌘← ⌥⌘→ ⌥⌘↑ ⌥⌘↓ | both | Focus Pane › … |
| Focus next / previous pane (layout order) | ⌘] / ⌘[ | both | Next Pane, Previous Pane |
| Maximize / restore the focused pane | ⇧⌘Return | both | Maximize Pane (checked) |
| Move the focused pane's divider | ⌃⌘← ⌃⌘→ ⌃⌘↑ ⌃⌘↓ | iTerm2 | Move Divider › … |
| Swap the focused pane with its neighbour | ⌥⇧⌘← ⌥⇧⌘→ ⌥⇧⌘↑ ⌥⇧⌘↓ | Rex | Swap Pane › … |
| Balance (fit every screen at one height) | none; double-click a divider for that split | iTerm2's Arrange Evenly, Rex's Balance | Balance Panes |
| Close the pane (the device keeps running) | ⌘W (the window's Close with one pane) | both | Close Pane |
| Close other panes | ⌥⌘W | iTerm2 (all panes in tab) | Close Other Panes |
| Pop the focused pane out to its own window | ⌘⇧O (today's), ⌥⌘Return | simee / Rex's Float | Open In › New Window |
| Broadcast input to every pane, on and off | ⇧⌘I | iTerm2 | Broadcast Input (checked) |
| Add or remove the focused pane from the broadcast | ⌃⌥⇧⌘I | iTerm2 | Broadcast This Pane |
| Tile every booted device | none | simee | Tile Booted Devices |

Not taken: ⌥⌘V and ⌥⌘H (iTerm2's profile pickers; simee has no profiles), ⌥⌘I (iTerm2's
current-tab broadcast, which is simee's ⌘⌥I panel toggle), ⌥⌘[ and ⌥⌘] (pane history), ⌘1–⌘9
(Rex's tabs, which are the 3D view's presets in simee), ⌘K (Rex's session switcher, the device
list's search in simee), and Rex's ⇧⌘[ ⇧⌘] tabs (simee's canvas has no tabs).

### Conflicts with simee

What the window does with a key today (`desktop/src/main.rs:1516` `on_key`, after the focused
element's `on_key`):

- **The device screen sees keys first.** `view.rs:611` `device_key` sends whatever `keys::map`
  maps, and `keys::map` (`keys.rs:26`) maps Return, the arrows, Home, End and the page keys
  **whatever modifiers are held** (`keys.rs:41-52`). Only ⌘-letter chords are left alone. So
  ⇧⌘Return, ⌘Return, ⌥⌘←, ⇧⌘←, ⌃⌘← and ⌥⇧⌘← would type Return or an arrow on the device before
  the window saw them. The fix belongs in `keys::map`: a Return or arrow with ⌘ held is the
  window's (`Ignore`), as ⌘⌥ letter chords already are (`keys.rs:29`). The device never got ⌘
  with those keys in the first place, since a HID `KeyStroke` carries only Shift.
- **⌘] and ⌘[ spin the 3D view** while it shows (`scene/mod.rs:158` `Command::for_key`). The 3D
  view draws one device (`scene::active`, `scene/mod.rs:406`), so it stays a one-pane view: ⌘3 in
  a split maximizes the focused pane and turns 3D on, and ⌘3 again goes back to the split, flat.
  While 3D shows there is only one pane on screen, so ⌘] and ⌘[ spin it. Otherwise they cycle
  panes. Neither binding changes.
- **⌘W is the window's Close,** and closing the main window ends the app, pop-outs included
  (docs/desktop.md "Pop-out windows"). Rune's standard Close item hands the key to the view
  first and closes only when no handler takes it (`rune/src/native_menu/standard.rs:152-170`,
  `Route::then_button`). So with two or more panes, `on_key` takes ⌘W and closes the focused
  pane. With one pane, it lets ⌘W through to close the window, as today. That is Rex's
  `client.close` order (pane, then tab, then window). A pane close never shuts its device down,
  just as closing a pop-out doesn't.
- **⌘⌥ chords stay the window's.** ⌘⌥S, ⌘⌥I, ⌘⌥R, ⌘⌥F, ⌘⌥L, ⌘⌥N and ⌘⌥1–9 are the panes and HUD
  (`panes.rs:583`, `sidebar.rs:340`). ⌥⌘arrows, ⌥⌘W and ⌥⌘Return don't collide with them. #842
  takes ⌘⌥P and ⌘⌥⇧P for presentation and ⌃⌘F for full screen, so the split map avoids those.
- **⌘D, ⇧⌘D, ⇧⌘I and ⌃⌥⇧⌘I** are unused today (no `Key::Command('d')` or `'i'` anywhere in
  `desktop/src`), and `keys::map` doesn't forward them to a device.
- **Device keyboards.** An iPad or an Android tablet with a hardware keyboard has its own ⌘ (or
  Meta) shortcuts: ⌘H, ⌘Tab, ⌘Space and app shortcuts. simee doesn't forward any ⌘ chord today
  (only ⌘⇧H Home, ⌘L Lock and ⌘S screenshot are simee's own). If a later issue forwards ⌘ chords
  to a device, the split chords above must stay reserved for the window. A "send ⌘ chords to the
  device" mode would need a visible way out, as a VM console's capture key does. This is an open
  question below.
- **Text fields** (the list's search, rename, the palette) get their keys first, so ⇧⌘← still
  selects to the line's start there.

## The desktop today

| Piece | Where | What it means for splits |
| --- | --- | --- |
| The stage | `view.rs:538` `stage` | One `body`: the selected device's `screen(s)`, a pop-out placeholder, or the empty placeholder, in `stage-area` with the HUD over it (`hud.rs:236` `main_overlay`). The split canvas replaces `body`. |
| One device screen | `view.rs:622` `screen` | `el().key("device-screen").aspect_fit(ratio)` with `native_surface` (iOS, zero copy) or `pixels_fit` / `turned` (Android). Pointer drags map to device pixels by the element's own size, keys go through `device_key`. A bezel band and the 3D slot wrap it. It reads `s.live`, `s.screen`, `s.native` and `s.screen_view`, which are all single. |
| The device a window owns | `main.rs:159` `State` (`live`, `screen`, `native`, `shape`, `paused`) | The main window holds one connection at a time, plus up to `PAUSED_LIMIT` = 4 paused Android screens (`main.rs:295`, about 10 MB each). |
| A pop-out | `popout.rs:183` `Popped`, `popout.rs:1073` `screen` | Already a self-contained device pane: `info`, `live`, `screen`, its own `NativeSurface`, `size`, `turn`, `shape`. The connection moves between windows instead of reconnecting. This is the struct to share. |
| Connecting | `main.rs:440-510` | iOS `Live::connect(ctx, udid, native, waker)`. Android `Screen::connect(udid, dir, stream_max_width(size), console)` with a console `Worker` per device. |
| Parking | `ios.rs:74` `set_visible` (#779), `android.rs:182` `set_visible` (#567, #772) | A hidden iOS device drops its frame watch and parks its capture thread. A hidden Android stream sends `hello 0` and keeps reading only what was already on its way. Both already run per connection, so per-pane parking is a call. |
| Stream size | `android.rs:93` `stream_max_width` | It asks emu for the largest whole-factor shrink that keeps the pixels a 760-point-tall screen shows (`SCREEN_POINTS`, `android.rs:83`). A pane half that tall could ask for half. |
| Dividers | `panes.rs:499` `handle` | The device list's and panel's drag handles: a `separator` role, `Cursor::ResizeEw`, `on_drag` with `d.clicks == 2` resetting the width. Split dividers copy this. |
| The canvas rule | docs/desktop.md "The right sidebar" (#641, #662) | "Nothing opens in the canvas, ever." The data views left for the sidebar. Splits keep the rule: the canvas holds only devices. |
| Keys | `main.rs:1516` | `panes::on_key`, `sidebar::on_key`, `popout::on_key` (⌘⇧O), `list::on_key` (⌘K), `palette::on_key` (⌘⇧P), then ⌘3, ⌘S and the 3D keys. |
| Window fit | `main.rs` `fit_window_for` | It fits the window to one device's screen at 760 points tall, plus the panes, capped at 1440 points for a landscape tablet. |

Headless renders from this worktree's debug build (`cd desktop && cargo run -- --snap <png> --scene
<scene>`): `demo` (an iPhone on the stage), `popped` (its device out in a pop-out, with the
stage's placeholder), `tablet` and `watch`. In each, the stage gives the whole area under its
toolbar to one aspect-fitted screen. In `tablet` (1280x800), the landscape screen spans the
stage's width and leaves bands above and below it. In `watch` (454x454, round), the screen fills
the stage's height and leaves bands on either side. Those empty bands are the room a second pane
would take.

## Design

### The split tree

```text
Node = Leaf(PaneId)
     | Split { axis: Row | Column, ratio: f32 (first child's share, 0.05..0.95), first, second }
```

- **Binary, with ratios,** as Rex's blocks are (`--ratio`). Splitting the focused leaf replaces it
  with a `Split` whose new child sits on the side asked for (right, down, left, up). Closing a
  leaf replaces its parent with the sibling. iTerm2's equal-split rows of three come from
  balancing, not from n-ary nodes.
- **`sim_core::split`** holds it with no Rune: rects from a canvas rect and a divider width,
  `neighbour(pane, direction)` (the pane whose rect overlaps the focused one's centre line
  nearest in that direction, as `rex focus left` moves by position, with optional `--wrap`),
  `order()` for ⌘] and ⌘[ (left to right, top to bottom, as iTerm2's Next Pane is),
  `move_divider(pane, direction, step)` (the nearest ancestor split on that axis), `swap(a, b)`,
  `balance(aspects)`, `best_fit_axis(rect)`, a minimum pane size, and serde for the settings. Its
  tests cover each operation and the round trip.
- **Balance fits screens, not halves.** Two side-by-side screens show at one height when the
  first child's share of the width is `wa / (wa + wb)`, where `w` is each screen's width at a
  common height (its aspect ratio, plus a bezel band if it has one). A phone beside a landscape
  tablet then gets about a fifth of the row, not half. A column balances on heights the same way.
  "Balance Panes", a divider's double-click (for its own split) and a new split all use that ratio.
  Rex's "Autobalance splits" (balance on every open and close, keeping dragged dividers) can be a
  setting, on by default.

### Panes and their devices

- **A `DevicePane`** is `popout::Popped` lifted into a module of its own (`desktop/src/pane.rs`):
  the device's info, its connection (`Live` or `android::Screen`), its own `NativeSurface`, size,
  turn, shape, layout rect and queued inputs. The main window's `live` / `screen` / `native` /
  `shape` become pane 0's, and a pop-out holds one `DevicePane`. `view::screen` and
  `popout::screen`, which are near copies today, become one `pane::screen(&DevicePane, focused)`.
- **One device, one place.** A device is in at most one pane or pop-out, because the connection
  (the HID session, the console worker) is owned and moved, never shared. Opening a device that's
  already in a pane focuses that pane. Opening one that's popped out focuses its window, as
  selecting does today.
- **An empty pane** (a new split before it has a device) shows the booted devices to pick from,
  a search, and "Boot…" for the rest. A boot from there goes through admission, as every boot does.
- **Putting a device in a pane:**
  1. Drag a row from the device list onto a pane, or onto a pane's edge to split there. The drop
     zones are a pane's centre (replace) and its four edge bands (split that way), drawn as a
     highlight while hovering, as iTerm2 and VS Code show where a dragged pane lands.
  2. The row's right-click menu and the device menu: Open In › Split Right / Split Down, beside
     today's New Window.
  3. The palette: each device row gets "Open in split right" and "Open in split down" (⌥Return
     on a device in the palette could mean split right).
  4. ⌘D or ⇧⌘D, then pick in the empty pane.
  5. **Tile Booted Devices** (View › Split, the palette): a balanced grid of every booted device
     that isn't popped out, up to the live cap, in the list's order, with rows chosen so each
     screen comes out as large as it can. A farm host gets its grid in one step.
- **Clicking a row in the list** does what it does today in the focused pane: it replaces that
  pane's device, or focuses the pane that already shows it. So a window with one pane behaves
  exactly as it does now.

### Focus and where input goes

- **The focused pane** is the window's selected device (`State::selected`). The stage toolbar's
  title, buttons and actions menu, the right sidebar's panes, ⌘S, the HUD and the status line
  all follow it, so none of them needs to know about the split. Changing focus is selecting:
  `debug.aim` and `debug.reload` run as they do on a selection now.
- **A pointer press** in a pane focuses it and goes on to its device in the same gesture
  (`on_drag`'s Down). Reaching a device shouldn't take a wasted tap, unlike a terminal, where a
  first click that only focuses costs nothing. Hover, the stylus and the wheel go to the pane
  under the pointer without focusing it. Rex's "Focus follows mouse" can be an option for keys,
  off by default.
- **Keys** go only to the focused pane (its screen element is the one `tx.focus`ed). Moving focus
  (⌥⌘arrows, ⌘] ⌘[, a click) moves Rune's focus to that pane's `device-screen:<pane>` element.
- **The focus indicator** is an accent edge on the focused pane, Rex's "Highlight active pane
  edges", which a window capture shows plainly. Inactive panes dim a little, iTerm2's "Dim
  inactive split panes" and Rex's "Fade inactive panes". Both are settings, and both are off in
  presentation.
- **Broadcast (⇧⌘I)** turns on iTerm2-style broadcast: the focused pane's input also goes to every
  pane in the broadcast set, all panes by default, and ⌃⌥⇧⌘I adds or removes the focused pane.
  - Touches and drags carry the position as a fraction of the source screen, mapped into each
    target's pixels, so identical clones (a farm's golden-image AVDs, iOS clones) get the same
    gesture. A pane whose screen has a different aspect ratio from the source's (beyond 1%) is
    left out, and its header says why, since the same fraction would land on different UI.
  - Text, keys and hardware buttons (Home, Back, rotate, volume) fan out as they are.
  - Device-wide actions from the toolbar or menus (shutdown, erase, delete, restart, CarPlay,
    fold) never broadcast. They act on the focused pane only.
  - Broadcast panes show iTerm2's stripe pattern, and a pill on the stage says "Broadcasting to 4
    panes". It turns off when the set drops below two panes.
  - Each pane's input still goes out on its own connection (the HID session or emu's display
    socket), so a stalled device doesn't hold up the others. The source's events go out first.
- **The 3D view, the stylus and the bezel** stay per pane. The stylus toggle acts on the focused
  pane only. A bezel band is drawn inside each pane's rect.

### Controls: shared toolbar plus a small pane header

- **The stage toolbar stays shared** and acts on the focused pane. That keeps one place for a form
  factor's controls (`controls.rs`, the overflow menu), and keeps the toolbar from multiplying in a
  grid of nine.
- **Each pane gets a compact header** (24 points): the device's name, platform badge and state
  mark, and on the right Maximize, Pop Out and Close (×). The header shows always, on hover or
  never, as Rex's "Pane header behavior" setting has it. The default is on hover, plus always on
  the focused pane. A header right-click opens the device's actions menu (`device_menu`) for that
  pane. A header drag moves the pane to another drop zone (swap or split), which is iTerm2's and
  Rex's pane drag.
- **Mixed platforms and form factors** need nothing special. Each pane aspect-fits its own screen
  (`aspect_fit`), with its own corner radius (`screen_radius`), turn and bezel. The toolbar
  changes with the focused pane's form factor, as it changes with the selection now. A round
  watch beside a tablet wastes room only until Balance gives the watch its share.

### Dividers, sizes and the window

- **Dividers** are 1-point hairlines in a 6-point grab area (`panes.rs:499`'s pattern:
  `role("separator")`, `Cursor::ResizeEw` or `ResizeNs`, `on_drag`, a double-click to balance).
  Dragging changes one split's ratio, clamped so neither side drops under the minimum pane size
  (160×200 points, an estimate to try). ⌃⌘arrows move the focused pane's nearest divider on that
  axis by 5% of its split, and with ⇧ added by 1 point per press (an estimate to tune).
- **Window size.** A split makes the window wider (right or left) or taller (down or up) by the
  new pane's fitted size when the display has room, as `popout::fit` sizes a pop-out. When it
  doesn't, the split divides the existing pane. Closing a pane doesn't shrink the window. The fit
  code gets the tree's fitted size from `sim_core::split::fitted_size(tree, screens, height)`,
  which #842's presentation also uses.
- **Maximize (⇧⌘Return)** draws only the focused pane, in the whole canvas, and parks the others.
  The header shows "1 of 4". ⇧⌘Return, a focus move (iTerm2 un-maximizes when another pane is
  selected) or a split restores the split. Rex's trackpad spread and pinch can map to maximize and
  restore later.

### Persistence

The canvas is saved in the settings file (`settings.rs`), versioned like the rest. It holds the
tree (axis, ratio, and each leaf's device by UDID or AVD name), the focused pane, whether a pane is
maximized, and the broadcast set: `canvas` for the main window, and `popout_canvas` by device if
pop-outs ever hold splits. At start, a leaf whose device isn't running shows that device as not
running with its Boot button, the way an empty selection does today. It never boots unasked. A
leaf whose device no longer exists becomes an empty pane. A settings file from before splits loads
as one pane with `selected` in it.

### Pop-outs

- ⌘⇧O (and ⌥⌘Return, Rex's Float Pane) pops the focused pane's device out. Its pane closes and the
  tree collapses around it, which is iTerm2's Move Session to Window.
- Popping back in (the pop-out's button, ⌘⇧O there, or closing it) puts the device in a new split
  beside the focused pane when the canvas already has two or more panes. With one pane it does
  what it does today, and the device becomes the selected one. (Open question: always split, or
  replace?)
- Pop-outs stay single-device in the first phases. A split pop-out would reuse the same canvas
  module, since a pop-out already has its own state, view and focus (`rune::open_window`).

### Presentation mode (#842): the interface

#842's research asks the split canvas for four things, and this design gives them:

1. **The canvas is one element** (`canvas::view(&Canvas, presenting) -> El`) that `view::stage`
   places. It holds one pane or a tree, so presentation hides the chrome around it without
   counting devices.
2. **A fitted size:** `sim_core::split::fitted_size(&Tree, &[ScreenSize], screen_h, divider)`
   returns the content size that shows each screen at its fitted height, with a hairline divider
   and no gutter.
3. **Per-pane chrome on a switch:** with `presenting`, headers, focus edges, dimming and broadcast
   stripes are hidden. Each pane's basic-controls strip (#842's) shows or hides with the window's
   setting, and acts on its own pane.
4. **Which pane takes keys:** the last pane pressed, with no visible ring. ⌥⌘arrows and ⌘] ⌘[
   still move focus.

Until the canvas lands, presentation treats the window as a list of one pane, so the split
doesn't change its shape.

### Performance with many live devices

The numbers we have (docs/benchmarks.md "Desktop: Rune's native Metal backend against wgpu", M3
Max, 2026-11-27, one device per window, Metal backend): idle CPU 1.00% (iOS) and 0.65% (Android)
of a core, idle GPU 0.63% and 0.00%. During 20 swipes in 20 s: CPU 10.0% and 20.5%, GPU 8.4% and
11.3%. Resident memory after the swipes: 126 MiB and 164 MiB. An Android 1080x2400 frame is about
10 MB of RGBA, and the "Android frame hand-off" table (a Linux VM, not the Mac) puts a changed
frame's whole window frame at about 16 ms there. No multi-device window has been measured.

Estimates, to be measured before any number is published:

- A window with N panes that all animate costs, at first order, N times one device's swipe CPU on
  Android, since every changed frame is read and uploaded. Nine Android panes at full size would
  be about 1.8 cores of window CPU going by the 20.5% figure (an estimate). iOS panes sample their
  IOSurfaces on the GPU with no copy, so they cost mainly GPU time and a capture thread each.
- **Ask for frames at the pane's size.** `stream_max_width` asks for a 760-point-tall screen. A
  pane `h` points tall should ask for `h × 2` pixels on the short side (whole factors only, so a
  half-height pane in a 2×2 grid gets a factor of 2, a quarter of the pixels). This needs a
  `Screen::set_max_width` that sends a new `hello`, which the stream protocol already accepts
  (`set_visible` sends one). The request is re-sent when a pane's rect settles after a resize, not
  on every drag frame.
- **Park what nobody sees:** panes hidden by a maximized pane, a pane under the minimum size, and
  every pane while the window is hidden or minimised all get `set_visible(false)`. Rune's
  `on_visible` (`rune/src/el/layout_watch.rs:195`, on screen means half showing) or the canvas's
  own layout says which.
- **Unfocused panes at a lower rate:** emu takes an `fps <n>` line per client
  (docs/design/desktop-and-display.md, Pacing). Unfocused Android panes can ask for 30 and the
  focused one keeps 60, which is a setting. iOS panes can skip presents the same way in their
  capture thread.
- **A live-pane cap.** Up to `live_panes` (default 9) panes stream live. Past that, the panes
  furthest down the focus history drop to 1 fps snapshots (`fps 1`, or one iOS present a second),
  with a "Paused: n live panes at most" note in their header. A click makes a pane live again,
  and the oldest live one drops in its place. The tree holds at most 16 panes (Rex's server
  default is 64). Tile Booted Devices lays out up to the cap and says how many it left out.
- **Measure first** (AGENTS.md): the first implementation PR adds the bench before any claim:
  window CPU, GPU and RSS with 1, 4 and 9 panes, idle and under a scripted swipe on every pane,
  on the same host and day, with the quiet-host protocol. Until then the claim sits under "Not yet
  measured" in docs/benchmarks.md.

## What Rune offers (pinned `e9233e3`)

| Need | Rune | Notes |
| --- | --- | --- |
| Nested rows and columns with fractional sizes | `row()`, `col()`, `grow`, `w_frac`, `h_frac`, `min_w` / `min_h` (used across `view.rs`) | Enough to draw a tree recursively. |
| A screen fitted in a pane | `aspect_fit`, `native_surface(…, SurfaceFit::Fill)`, `pixels_fit` | One `NativeSurface` per pane, as each pop-out has one already. |
| Dividers | `on_drag` (`Drag { phase, dx, dy, clicks, data }`), `Cursor::ResizeEw` / `ResizeNs`, `role("separator")` | A pressable separator is announced as a splitter (`rune/src/a11y/roles.rs:36`). |
| Focus | `focusable`, `Tx::focus(key, ring)` (`el/tx.rs:813`), `Tx::focused`, `focus_within` (`el/tx/keys.rs:72-94`), `focus_border` / `focus_ring` (`el/focus.rs`) | Directional focus between panes is the app's job (from the tree), which is fine. |
| Shortcuts | `on_key` bubbling from the focused element to the window, `MenuItem::key_equivalent(…).keys_first()` (`native_menu/mod.rs:233`) | ⌘W reaches `on_key` before the standard Close (`native_menu/standard.rs:152-170`). |
| Visibility | `El::on_visible` (`el/layout_watch.rs:195`), `App::on_visibility` | For parking panes. |
| Window size | `tx.resize_window` (used by the fit) | Unchanged. |
| A ready split view | `rune_kit::shell::Split` (`rune-kit/src/shell/split.rs`) | The window shell: sidebar, main and inspector with resize grips. It isn't a recursive tree and can't be reused for one. Its lost-release grip (`rune-kit/src/grip.rs`) is `pub(crate)`. |
| Dragging a device row onto a pane | `drag_out` + `DragItem::within_app` (`drag_out/mod.rs:262`), `on_drop_files` (`el/drop.rs:260`) | Only file paths reach an in-app drop target. A typed payload ("device udid") can't. The app can track the row's own `on_drag` over the canvas's layout rects instead, since a held pointer's moves keep going to the element that was pressed. |

Gaps to file on anomalyco/rune (the Rune-issue rule), none of them blocking:

- **R1. Typed in-app drag and drop.** `on_drop_*` targets receive only file paths. `DragItem::data`
  custom MIME entries and `within_app` exist, but a drop target can't read them. A device row
  dragged onto a split pane (and later a tool chip, or a tab moved between windows) needs a drop
  target that accepts the app's own payloads, with the drag image and drop highlight Rune already
  draws for files.
- **R2. A recursive split view in rune-kit:** a tree of panes with dividers that drag, take
  keyboard steps and announce themselves as splitters with a value, plus a public form of
  `grip.rs`'s lost-release handling. Apps keep writing this by hand (simee's panes, now its
  canvas).
- **R3 (check while building).** Whether `on_visible` reports an element hidden under a sibling,
  for example a maximized pane drawn over others, or only scrolled out. The canvas can track this
  itself either way.

## Implementation plan

Each issue is `area:desktop` unless noted. "Cloud-ready" means headless scenes and `Runtime`
tests on Linux or a cloud host can check it. "Needs-local" means checking it needs a live macOS
window with real devices.

| # | Title | Scope | Route |
| --- | --- | --- | --- |
| 1 | core: `sim_core::split`, a split tree of panes with layout, neighbours, resize, swap, balance and fitted size | Pure logic and serde, unit tests, no desktop change | cloud-ready, Sonnet |
| 2 | desktop: `keys::map` leaves ⌘-held Return and arrows to the window | The device stops getting ⇧⌘Return or ⌥⌘← as Return or an arrow. Tests | cloud-ready, Sonnet |
| 3 | desktop: one `DevicePane` for the main window and pop-outs | Lift `popout::Popped` and merge `view::screen` with `popout::screen`, with no behaviour change. Scenes byte-identical | cloud-ready, Opus |
| 4 | desktop: split the canvas, with ⌘D, ⇧⌘D, ⇧⌘arrows, ⌘Return, focus keys, ⌘W, dividers and an empty pane | `canvas.rs` on issues 1–3. Focus as the selection, the pane header, the View › Split menu, palette entries. Scenes `split-2`, `split-4`, `split-mixed` (phone, tablet, watch) | cloud-ready, Opus |
| 5 | desktop: maximize, swap, balance and close-others for split panes | ⇧⌘Return, ⌥⇧⌘arrows, ⌃⌘arrows, Balance, ⌥⌘W, and ⌘3 maximizing into the 3D view | cloud-ready, Sonnet |
| 6 | desktop: put devices in panes from the list, the device menu and the palette, and Tile Booted Devices | Drop zones (app-side drag, R1 workaround), Open In › Split Right/Down, tiling up to the cap | cloud-ready, Opus |
| 7 | desktop: the split canvas persists in the settings | `canvas` in `settings.rs`, migration from `selected`, devices not running, removed devices | cloud-ready, Sonnet |
| 8 | desktop: split panes park, size their streams and keep to a live cap | Per-pane `set_visible`, `Screen::set_max_width`, `fps` for unfocused panes, `live_panes`, plus the bench and a "Not yet measured" row | needs-local (bench), Opus |
| 9 | desktop: broadcast input across split panes | ⇧⌘I, ⌃⌥⇧⌘I, fraction-mapped touches, the aspect-ratio filter, stripes and pill, no device-wide actions. Fake-device tests | cloud-ready, then a device check on two clones |
| 10 | desktop: pop-outs and split panes | ⌘⇧O and ⌥⌘Return from a pane, popping back in beside the focused pane, and the list's marks | cloud-ready |
| 11 | desktop: the split canvas for presentation mode | The four interface points for #842, after #842's issue 1 and this plan's issue 4 | cloud-ready, after both |
| 12 | docs: split panes in docs/desktop.md | Shortcut table, scenes, settings keys. Can land with 4 | cloud-ready |
| R1 | anomalyco/rune: typed in-app drag and drop to `on_drop` targets | See the Rune gaps | upstream, plus a simee tracking issue |
| R2 | anomalyco/rune: a recursive split view and public drag grip in rune-kit | See the Rune gaps | upstream, plus a simee tracking issue |

Issues 1–4 make a usable split. 8 should follow 4 quickly, before a farm user tiles nine Android
devices at full resolution.

## Open questions for the owner

1. **⌘Return:** Rex's Split Best Fit, or keep it free? It is iTerm2's full screen, and #842 uses
   ⌃⌘F for that.
2. **A press on an unfocused pane:** focus it and pass the touch to the device (proposed), or focus
   only, as terminals do?
3. **Broadcast scope:** only panes whose screens match the source's aspect ratio (proposed), or
   every pane, with mismatches allowed?
4. **The live-pane cap:** 9 live panes and 16 panes at most, with 1 fps snapshots beyond the cap.
   Are those the right numbers for the farm hosts you use?
5. **Popping back in:** a new split beside the focused pane (proposed when there are two or more
   panes), or replace the focused pane's device as today?
6. **Split pop-outs:** should a pop-out window hold its own split (a second monitor's grid), or stay
   one device?
7. **Forwarding ⌘ chords to iPads and tablets:** wanted at some point? If so, the split chords stay
   reserved and a capture mode needs a visible way out.
8. **Autobalance:** on by default (Rex's setting: balance on open and close, keep dragged dividers)?
