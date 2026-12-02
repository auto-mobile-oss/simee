# Desktop split view

The desktop's stage can show any number of live device screens side by side (epic #1461). This
note says how it is built and how pop-out windows (#1459) and per-pane 3D cameras (#1460) plug in.

## The tree

`desktop/src/split.rs` is the pure part, with its own unit tests: a binary tree whose leaves are
panes (a device by UDID or AVD name, or none, and a 2D/3D choice) and whose inner nodes split two
subtrees side by side or one above the other at a ratio. It splits a pane toward an edge, closes
one (its sibling takes the room), holds a divider so no pane is narrower than 160 points, finds
the pane beside another for keyboard focus, says where a drop lands in a pane (its middle, or an
edge band a quarter of its side deep, at most 140 points), and applies a drop of a device or of
another pane. It serializes as it is; `Tree::repair` makes a hand-edited file drawable.

## The window's side

`desktop/src/split_view.rs` runs the tree in the main window (#1457, #1458):

- The focused pane is the stage as it always was: the selection, its connection, the toolbar,
  keys, inspector, Tools pane and 3D view follow it. Selecting a device in the list shows it in
  the focused pane, or focuses the pane already showing it.
- Every other device on screen has one side connection (a `popout::Popped`, the same thing a
  pop-out window owns). Focusing a pane swaps connections rather than reconnecting: the device
  leaving focus moves to the side, the one gaining it moves in, so the last frame stays up.
- A device streams once however many panes show it, and only devices on screen stream: a side
  connection no pane needs is let go on the next poll (an Android screen is paused, as switching
  away from it always was).
- Every pane takes the pointer: the first press in an unfocused pane focuses it and does its job
  in the same gesture (a tap or swipe on its screen reaches its device; in 3D a drag beside the
  body orbits). Focus moves on press-down; hover and the stylus never move it.
- Each pane keeps its 2D/3D choice and its own camera, and every 3D pane draws at once: the
  compositor keeps one GPU job (targets, uniforms, draw) per pane slot, keyed by the slot's
  effect mark, beside the focused pane's. The focused pane's camera is the window's; a pane's
  camera moves there as it takes focus and back as it loses it. Cameras are not saved yet.
- The tree is saved per window in the settings (`stage_splits`, key `main`) and restored at
  launch. A pane whose device is not running offers Boot; one whose device is gone says so.
- Drag and drop: a device row onto a pane (middle shows it there, an edge splits toward it, the
  zone is highlighted), a pane's title onto another pane (middle swaps, edge moves it). Menu and
  key equivalents: Open In › Split Right / Split Below on the device menu, Move to Pane on the
  pane menu, ⌘D, ⌘⇧D, ⌘⌥W, ⌘⌥ plus an arrow (focus) and ⌘⌥⇧ plus an arrow (swap).

## Pop-outs (#1459)

Every window holds a tree. `split_view::Host` is what a window with a tree does for its panes
(names, splitting, closing, focus, 2D/3D, drops, Move to, cameras, keys); the main window's
`State` and a pop-out's `popout::Window` implement it, so the panes, titles, dividers, pane menu,
drop highlight, 3D slots and ⌘D / ⌘⇧D / ⌘⌥W / ⌘⌥ arrow keys are the same code in both. A pop-out
with one flat pane looks as it always did (fitted to its device's shape); with several panes, or
one in 3D, it draws its tree and drops the shape lock. Its focused pane's device is the window's
own connection (toolbar, keys, sidebar); the others are side connections, and focusing a pane swaps
them, so nothing reconnects. Every 3D pane draws at once through the pop-out's own compositor
(`scene::Scene` implements `Compositor` for `popout::Window` too; a pop-out has no window scene, so
each pane's job is its own, and its camera turns but its screen isn't touched in 3D yet).

`desktop/src/windows.rs` is the pure part, tested on its own: window keys (`main`, `popout-1`, …,
the smallest free number), a desktop point mapped into a window, where a drag that left its window
lands (`drop_at`: another window's pane and zone, another window's blank part, outside every window,
or back over its own), and which saved pop-outs reopen with which devices (`restore_plan`).
`split.rs` adds `Tree::lift` (the last pane leaves an empty one), `remove_device` and `receive`
(a pane from another window: the drag's target, or the focused pane when empty, else beside it).

A device is in one window at a time, so it streams once however many windows are open. The
`popout::Hub` lists each pop-out's devices, its panes' rectangles and place, and carries the traffic:
a moving pane's `Transfer` (with its device's `Popped` when the window it left had one; every pane
of that window showing the device goes with it), connections a pop-out asks the main window to make
(the main window has the simulator service and the Android backend; an Android display is made on
its thread and delivered when ready), connections let go (the main window keeps an Android screen
paused), new windows a pop-out asks for, recalls (a device wanted out of a pop-out: Pop Back In on
one device of a split, a list row dropped elsewhere), Boot from a pop-out's pane, and each pop-out's
tree for the settings. A pop-out whose last pane leaves closes; closing one with several panes asks
nothing, gives its focused device back to the main window and lets the others' connections go,
their devices still running.

Drags: a pane title (or a device row of the main window's list) let go outside its window takes
`Drag::screen_point` to `windows::drop_at` over the hub's windows; outside every window it opens a
new pop-out under the pointer. The target window doesn't light its zone during the drag (it gets no
pointer events). Menu equivalents: the pane menu's Move to Main Window / Move to Window N · name /
Move to New Window, and Pop Back In (one pane of a split goes back alone).

Persistence: each pop-out's tree is saved under its key in `stage_splits` as it changes, and
`popout_windows` lists the pop-outs open (with their frames, noted at quit). At launch, once the
devices are listed, they reopen; a device the main window shows stays there, and each window asks
for its devices' connections. A pop-out its user closes is forgotten. Headless scenes of a pop-out
on its own: `--scene popout-split`, `popout-split-3` (a 3D pane), `popout-split-drop`.

## Cameras (#1460)

The minimum is here: concurrent 3D, one camera per pane. What #1460 adds: saving each pane's
camera with the tree, linked devices (a CarPlay pair, hinge controls) in panes that aren't
focused, and sharing one pipeline between the panes' jobs (each job builds its own today, about
10 ms on the first frame a pane shows 3D).
