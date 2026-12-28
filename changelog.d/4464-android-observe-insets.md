---
kind: added
---
Android `observe` display insets and mid-read rotation (#4464, #4473): each display of the native reader's frame carries `insets` (system bars visible and stable, the cutout's edges and shape, gesture areas, `tappable_element`, which bars show; API 30 and later, read from the window manager's dump on every capture and left out when it can't be read), and `rotation` is dropped when a display change landed during the read. A tap on an app's node under a visible status bar or three-button navigation bar moves into the part the bars leave, and a node wholly under one is refused naming the bar. The stock path's frames have no insets yet (#4568).
