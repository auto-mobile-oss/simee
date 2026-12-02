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

A pop-out window gets a `Tree` of its own, saved under its device's key in `stage_splits`, and a
`SplitView` of its own in `popout::Window`; the code in `split_view.rs` that takes `&mut State`
moves behind a small trait both window states implement (selection, connection slots, status,
actions), as `debug::Queue` and `requests::Streams` already do for the sidebar.

Moving a pane between windows is `Tree::take` in one window's tree and `Tree::drop_pane` in the
other's (both tested here). The device's connection travels with it through the `popout::Hub`
the windows share, as a popped-out device's does today: the source window hands its `Popped`
(side or focused) to the hub, and the target window takes it on its next poll, so a pane moves
without reconnecting. A drag that leaves one window and enters another needs the pointer in
desktop coordinates (`Drag::screen`) and each window's pane rectangles in the hub.

## Cameras (#1460)

The minimum is here: concurrent 3D, one camera per pane. What #1460 adds: saving each pane's
camera with the tree, linked devices (a CarPlay pair, hinge controls) in panes that aren't
focused, and sharing one pipeline between the panes' jobs (each job builds its own today, about
10 ms on the first frame a pane shows 3D).
