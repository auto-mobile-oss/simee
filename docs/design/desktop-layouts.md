# Desktop layouts for many devices

Prototypes for #281 (part of #272): three arrangements of the desktop window, compared with 5, 30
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

No list. Each device is a tile (state mark, name, runtime, platform and state); the inspector is a
card over the right edge with the selected device's screen above its panes, shown or hidden from
the top bar.

| 5 | 30 | 100 |
|---|----|-----|
| ![](desktop-layouts/grid-5.png) | ![](desktop-layouts/grid-30.png) | ![](desktop-layouts/grid-100.png) |

- Best for the question "what is my fleet doing": 100 devices are 20 rows of tiles, and booted ones
  sort first.
- The tiles are the place to put live thumbnails and per-device CPU and memory later (#701).
- The screen shrinks to a thumbnail in the card, so working on one device is worse than today;
  the grid wants a "focus" step into the three-pane window.
- Tiles are not virtual (100 is fine; a few hundred need `virtual_rows` per tile row), and the card
  covers the grid's right edge when the window is narrow.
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
overview. The stage toolbar gap noted under (a) remains.
