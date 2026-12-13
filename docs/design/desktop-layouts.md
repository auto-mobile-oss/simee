# Desktop layouts for many devices

Prototypes for #281 (part of #272; #1348 adds `placed` below): three arrangements of the desktop window, compared with 5, 30
and 100 devices. The owner picked (a) on #281, so the rail is the default window.
`SIMEE_LAYOUT=panes` keeps the window as it was before the rail; `grid` or `b` and `tabs` or `c` select the other
two (`rail` or `a` is the default). The code is `desktop/src/layouts.rs`; it reuses the
window's own device rows, stage and sidebar panes, so a prototype costs the arrangement only.

Every screenshot is a headless scene (`layout-<panes|rail|grid|tabs>-<5|30|100>`), rendered on
Linux with Mesa's lavapipe at 1340×870 points, dark theme, one booted iPhone selected, about a
third as many booted devices as shut-down ones:

```bash
VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json \
  cargo run -- --snap shot.png --scene layout-grid-100
```

`cd desktop && cargo test layouts` renders every scene and checks that each layout's parts are there.

## Today's panes (baseline)

List, stage and inspector. The list is virtual and grouped (Booted, then platform and runtime), so
100 devices cost a scroll, not a slower window. What it cannot do is show more than one device's
state at once: a booted fleet is a list of names.

| 5 | 30 | 100 |
|---|----|-----|
| ![](desktop-layouts/panes-5.png) | ![](desktop-layouts/panes-30.png) | ![](desktop-layouts/panes-100.png) |

## (a) Three panes with a collapsible tool rail

The inspector, when closed, leaves a 48-point rail of its panes' icons (Tools, Logs, Network and so
on) instead of a blank edge. A click opens that pane in the full inspector; the existing toggle
closes it again.

| 5 | 30 | 100 |
|---|----|-----|
| ![](desktop-layouts/rail-5.png) | ![](desktop-layouts/rail-30.png) | ![](desktop-layouts/rail-100.png) |

- Costs the least: the list, shortcuts, settings and every existing test are the same.
- Gives the device the whole stage while keeping the panes one click away.
- Does nothing for the device count: at 100 it is the baseline's list.
- The stage toolbar still reserves the closed inspector's toggle slot beside the rail (a prototype
  gap).

## (b) A device grid with a floating inspector

No list. Each device is a tile: its last frame at low resolution (#1351), then its state mark, name,
runtime, platform and state, and how old the frame is ("12 s ago", "no frame yet"). A click
selects a tile and a double-click opens the device in the rail layout. The inspector is a card
over the right edge with the selected device's screen above its panes, shown or hidden from the
top bar.

| 5 | 30 | 100 |
|---|----|-----|
| ![](desktop-layouts/grid-5.png) | ![](desktop-layouts/grid-30.png) | ![](desktop-layouts/grid-100.png) |

- Best for the question "what is my fleet doing": 100 devices are 20 rows of tiles, and booted ones
  sort first.
- Thumbnails (#1351): a running device's frame is captured about once a second by one worker for
  the whole grid (four captures a second in all, so each of 30 running devices in view refreshes
  every 7.5 s), only for the rows in view, and never for a device that is off or parked. A device
  that is off shows the frame kept before it shut down: the API's `thumbnail` keeps each one on
  disk (`<avd>/simee/thumbnail.png`; iOS in simee's state directory), and `shutdown` keeps the
  last frame first. At most 240 pixels on the long side (an iPhone's is 109 x 238, about 100 KB in
  memory); the window keeps 24 MB of them, the least recently shown going first. Logic and
  policy: `sim_core::thumbnail`; the worker: `desktop/src/thumbs.rs`.
- The tiles are the place to put per-device CPU and memory later (#701).
- The screen shrinks to a thumbnail in the card, so working on one device is worse than today;
  the grid wants a "focus" step into the three-pane window.
- Tile rows are virtual (`virtual_rows`): only the rows in view and a little past are built, so a
  tile out of view draws no thumbnail. The card covers the grid's right edge when the window is
  narrow.
- Loses the list's search, sort, collapsing and hiding until the grid grows them.

## (c) A tabbed workspace per group of devices

A tab strip over the three panes: Booted first, then one tab per runtime (largest first). The list
beside the stage holds only the open tab's devices.

| 5 | 30 | 100 |
|---|----|-----|
| ![](desktop-layouts/tabs-5.png) | ![](desktop-layouts/tabs-30.png) | ![](desktop-layouts/tabs-100.png) |

- Keeps today's working view for one device and cuts a 100-device list to 13 to 23 rows.
- The grouping is the owner's to define: runtime is what the prototype uses; a user's own groups
  (a farm, a project, a test run) would be the real feature and need saved state.
- Tabs multiply with runtimes: at 100 devices six tabs fill the strip's left half, and a host with
  many runtimes needs an overflow menu.
- A device is in two tabs when booted (Booted and its runtime).

### (c) as shipped (#1352)

Tabs became a supported layout beside the rail (`desktop/src/tabs.rs`; the grouping, order,
filter and overflow are `sim_core::device_groups`). What changed from the prototype above:

- The user's own groups come first, saved in the settings; a device is dragged onto a group's tab
  to join it. Runtime tabs hold the devices in no group.
- Booted is a filter at the strip's end, not a tab: a booted device is listed once, in its group.
- Tabs that don't fit go into a More menu, the open tab always kept in the strip (the priority+
  pattern: the Chrome modern-web-guidance tabs guide and Salesforce's Lightning tabs keep the
  selected tab out of the overflow and hide the tabs before it instead).
- Tooling is a page from the list's bottom group, as #1348 places it, not an inspector tab.
- The View menu's Tabs Layout (⌘⌥T) and a switch in the window choose the layout; the settings
  keep it, and `SIMEE_LAYOUT` overrides it for a run.

| 30 devices, two groups | 100 devices, the open group kept past More | More open | Light |
|---|---|---|---|
| ![](desktop-layouts/tabs-groups-30.png) | ![](desktop-layouts/tabs-groups-overflow.png) | ![](desktop-layouts/tabs-groups-more.png) | ![](desktop-layouts/tabs-groups-light.png) |

Scenes: `tabs-5`, `tabs-30`, `tabs-100`, `tabs-overflow`, `tabs-more`, `tabs-booted`, `tabs-menu`,
`tabs-light`, `tabs-tooling` (`cd desktop && cargo test tabs` renders them and drives the strip).

## Comparison

| | Today | (a) Rail | (b) Grid | (c) Tabs |
|---|---|---|---|---|
| One device's screen and tools | full | full, more room | thumbnail in a card | full |
| Seeing many devices at once | list rows | list rows | tiles, 20 per screen | one group's rows |
| 100 devices | scroll | scroll | scroll | 13 to 23 per tab |
| Change from today | none | small | new window kind | medium |
| Reuses search, sort, hide | yes | yes | no | partly |

## Recommendation

Ship (a) now and build toward (c). The window's job is working on one device, and (a) and (c) keep
that intact; (a) is nearly free and recovers stage width. Real device groups (c) answer the count
problem better than a bigger list, since a person with 100 devices thinks in groups already.
Keep (b) as a separate fleet overview, not the main window: it is the only layout that shows many
devices' state together, which is what #701's resource mode and #277 want, and it can open a
device into the three-pane window.

Decision (owner, #281): (a) is the default window. Build toward (c), and keep (b) as a fleet
overview. The stage toolbar gap noted under (a) remains. Updated (owner, 2026-12-01): (a) and (c)
are the supported layouts; (c) shipped in #1352 (above).

# Where each pane and tool lives, by scope (#1348)

Part of #1348 (the owner picks the design, as on #281). Prototype: `SIMEE_LAYOUT=placed`, code in
`desktop/src/placement.rs`; the headless scenes are `placed-5`, `placed-30`, `placed-100` and
`placed-android` (same recipe and settings as above: lavapipe, 1340×870 points, dark).

The owner's complaint: the Tooling pane (Android SDK images, emulator, platform-tools, updates,
cleanup) is a tab of the inspector beside an iOS device it has nothing to do with.

| Today: Tooling beside an iPhone | Proposed: Tooling is a left-pane page |
|---|---|
| ![](desktop-layouts/today-tooling.png) | ![](desktop-layouts/placed-5.png) |

## Three scopes

- **Device**: about the selected device. Its facts, screen, input, logs, files, network, apps.
  It goes where the device is: the stage toolbar and the inspector.
- **Platform**: about every device of a platform, and what they run on: the Android SDK, Xcode
  runtimes. It changes with no device selected and means nothing for one of the other platform.
- **Fleet or host**: about the machine or the window, whatever is selected: host load, the API
  server, the device list, creating devices, the camera sources the host has, recordings across
  devices, simee's own settings.

Each item also carries the platforms it applies to (`iOS`, `Android`, `both`), the way `help`
lists each API method's platforms (AGENTS.md).

## Inventory

Sources: `desktop/src/sidebar.rs` (`PANES`), `registry.rs` (`SECTIONS`), `tools.rs`, `view.rs`
(`sidebar`, `sidebar_bottom`, `Toolbar`), `controls.rs`, `panes.rs` (`ViewItem`), `device_menu.rs`,
`palette.rs`. "Today" is where it sits now; the scope is what it is about.

### Inspector panes (`PaneId::ALL`)

| Pane | Scope | Platforms | Notes |
|---|---|---|---|
| Tools | device | both | Sections below. |
| Logs | device | both | Also a toolbar toggle. |
| Network | device | both | Shaping presets and one row per request are the device's; Inspect HTTPS is per device (`network_inspect` names it). The host's half, the CA and each device's proxy port, is the Settings window's Network page (#1372). |
| Storage | device | both | App containers. |
| Processes | device | both | |
| Preferences | device | both | App prefs; Android is a placeholder (#179). |
| Database | device | both | Placeholder on both (#185). |
| Certificates | device | both | The device's trust store, and whether this device trusts simee's inspection CA; **CA in Settings** opens the Network page, where the CA itself is (#1372). |
| Memory | device | both | The same tools on both platforms. |
| Camera | device | both | The device's links and a list of sources to link (#1372). The catalog with previews is the Camera sources page. |
| **Camera sources** | **host** | **both** | The host camera permission and its fix, every source's live thumbnail, and which devices' cameras use each (`camera_links` with no device). Split out of Camera (#1372). |
| **Tooling** | **host** | **Android and iOS: one section each (#1371); Apple setup later (#1357)** | Android: SDK images, emulator, platform-tools, updates, cleanup. Apple: Xcodes, simulator runtimes, SDK mismatches, simulator cleanup. The one pane that is not about the selected device; host-wide, not one platform's. |

### Tools pane sections (`registry::SECTIONS`)

| Section | Scope | Platforms |
|---|---|---|
| Render overlays, Accessibility, Hardware, Biometrics, Status bar, Location | device | iOS |
| Dev overlays (grid, safe area, ruler, magnifier) | device (drawn over the stage) | both |
| State, Network, Files, Apps and processes, Notifications, Input, More | device | both |
| Audio | device | both (a section for each) |
| Camera (links) | device | both |
| Pairing (Wear OS, CarPlay) | device, with a companion | both |
| Car | device | both (Android Auto, CarPlay) |
| Screen, streaming and logs | device (recordings of it) | both |
| Shaping (Network pane) | device | both |

Within them the method table adds tools by platform and form factor (CarPlay on iPhones, the
D-pad on TVs): that filter is #1350.

### Left pane

| Entry | Scope | Platforms |
|---|---|---|
| Sidebar toggle, Refresh | fleet | both |
| Search, sort | fleet (the list) | both |
| Window work line ("1 device booting") | fleet | both |
| Host summary (resource mode) | fleet | both |
| Device list (rows, groups, context menu) | fleet; a row is a device | both |
| New device | fleet | both |
| Resources (⌘⌥R) | fleet | both |
| API status | fleet | both |
| *(Tooling: proposed)* | host | Android, then iOS |
| Recordings, Camera sources (#1372) | host | both |

### Stage toolbar and menus

| Control | Scope | Platforms |
|---|---|---|
| Title and its menu (rename, open in, duplicate, erase, delete, reveal) | device | both |
| Boot, job label | device | both |
| Controls (`controls.rs`): Home, Lock, Rotate, Appearance, fold postures, CarPlay, crown, D-pad, XR look, stylus, Back/Recents, Screenshot, Shut down | device, by form factor | per kind (iOS: phone, tablet, watch, TV, Vision; Android: phone, tablet, foldable, watch, TV, XR, car) |
| Logs toggle, pop out, 3D view, face on, flip, "More" | device | both |
| Inspector toggle, rail (layout a) | window | both |
| View menu: Sidebar, Inspector, Resources, Logs, Network, Frame rate | window (Logs, Network, Frame rate: device) | both |
| Command palette (⌘⇧P): tools, panes, sections, devices | all scopes | both |
| New device sheet | fleet | both |
| Pop-out window and its sidebar | device | both |

simee's own settings are a store (`settings.rs`, #280) that the Settings window edits (⌘,, #1370, docs/desktop.md "Settings window").

## Placement by scope

- **Device → the inspector and the stage toolbar, as today.** Nothing moves. The tab bar offers
  only these panes; #1350 narrows the Tools sections and the toolbar by platform and form
  factor, so an iPhone never lists Android tools.
- **Host (or platform) → a page in the left pane's bottom group**, between Resources and API. Pressing the
  entry shows the page in the stage's place (the device's screen steps aside; selecting a device
  closes the page). It is there whatever is selected, so an iOS device's inspector never carries
  it, and an Android SDK page is one press away with no device at all. Today that is Tooling;
  Xcode runtimes (#864) become a second section of the same page, so both platforms' tooling is in
  one place.
- **Fleet or host → the left pane** (the list, New device, Resources, API, and the next entries
  of the same group), **a fleet view** where the question is "what is my fleet doing" (the grid
  of layout (b), tiles with cached frames, #1351), and **a Settings window** for configuration
  that is not a view (the tooling policy and pins #863, API and MCP settings, the layout, pane
  defaults). Mixed panes split: the Camera pane keeps the device's links, and the source catalog
  becomes a host page; the Network pane keeps shaping and requests, and the CA moves to host
  settings.

## Scenes at 5, 30 and 100 devices

The placement does not change with the device count: the bottom group is pinned below the
scrolling list, and the page is independent of it.

| 5 | 30 | 100 |
|---|----|-----|
| ![](desktop-layouts/placed-5.png) | ![](desktop-layouts/placed-30.png) | ![](desktop-layouts/placed-100.png) |

An Android device selected (the same page; the inspector's tabs, and the Tools pane, are the
Pixel's):

![](desktop-layouts/placed-android.png)

For the fleet view at 5, 30 and 100 devices see the grid scenes above (`grid-5`, `grid-30`,
`grid-100`): the tiles are where per-device load and a host summary would go.

## Options considered

| | Where Tooling goes | For | Against |
|---|---|---|---|
| 1 | Hide the tab unless an Android device is selected (#1350 only) | Smallest change | Tooling vanishes while an iOS device is selected, and appears beside an unrelated device otherwise: still the wrong place, and the SDK can't be reached with no Android device |
| 2 | **A page in the left pane's bottom group (prototype)** | Where the owner expects it; sits by Resources and API; reachable with any or no selection; Xcode joins it; no cost at 100 devices | The page covers the stage while open; the group grows by one row per page |
| 3 | A Settings window | Right for policy and pins; keeps the main window small | Inventory, updates and cleanup are used while working, not set once; a window is further away |
| 4 | A fleet view (grid) with host cards | Shows fleet state and host tools together | A new window kind (#281's finding for (b)); Tooling isn't a fleet state, so it would live there only by being near it |

## Recommendation

Take option 2 for Tooling now, #1349, and keep the rest of the design as a direction:

1. The inspector is for the selected device and nothing else (#1350 filters it by platform and
   form factor).
2. Platform and host items are pages of the left pane's bottom group. It stays short (Resources,
   Tooling, API, then Recordings, Camera sources and Health when they become pages); past six
   entries the group folds the pages into a disclosure.
3. Configuration that is set once goes to a Settings window, not a pane.
4. The grid (layout b) stays the fleet overview, as decided on #281.

Done in #1349: Tooling is a page of the left pane's bottom group in every layout with a left
pane (rail, the default; panes; tabs, whose group list gains the entry), not only under `placed`.
The inspector never offers a Tooling tab; the palette, a saved Tooling pane and the Tools pane's
`tooling_*` tools open the page. The grid has no left pane, so its inspector card keeps the tab
until the grid's future is settled (#1351).

Done in #1372: Recordings and a new Camera sources page join Tooling in every layout with a left
pane. The Camera pane is split: it keeps the device's links and a list to link from, and the host
camera permission, the catalog's previews and which devices use each source move to the Camera
sources page. The bottom group is now Resources, Tooling, Recordings, Camera sources, Health (#2382) and
API: six entries (the limit was five until Health), so nothing folds yet; a seventh folds the pages under one "Host pages" disclosure
(`placement::folds`, `view::entries_for`). A host page loads its data whichever device is
selected, or with none (`Debug::set_page`). Network and Certificates keep the device's half;
the host's half (simee's inspection CA and every device given it, with its proxy's port) is the
Settings window's Network page, read through `inspect_ca` with no device, and the Certificates
pane links to it. It is a Settings page, not a left-pane page, because it is looked at rarely and
changes only when a device turns inspection on.

| The Camera sources page beside the iPhone's Camera pane (`placed-camera-sources`) |
|---|
| ![](desktop-layouts/placed-camera-sources.png) |

| The host's inspection CA on the Settings window's Network page (`settings-network`) |
|---|
| ![](desktop-layouts/settings-network.png) |

Remaining gaps: the page replaces the stage instead of sharing it; its title names the platform
sections it holds ("Tooling · Android SDK and Xcode", #1371). The scenes are dark only.

## Implementation issues

- #1349: move Tooling to the left pane's bottom group (this design's option 2).
- #1350: filter the inspector, the Tools sections and the toolbar by platform and form factor.
- #1370: a Settings window for host- and fleet-wide configuration (built: General, Layout,
  Android, Tooling policy and pins, API & MCP; `settings-*` scenes).
- #1371: an Xcode runtimes section on the Tooling page, after #864 (done: the pane's "Xcode and
  simulator runtimes" section over `tooling_inventory` and `tooling_cleanup` with `platform: ios`).
- #1372: split the mixed panes and add host pages (done: Camera sources split from Camera;
  Recordings and Camera sources are pages in every layout with a left pane and load with or
  without a device; the group folds past six entries; the inspection CA of Network and
  Certificates is the Settings window's Network page).
