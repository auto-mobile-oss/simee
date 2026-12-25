---
kind: fixed
---
On iOS a `tap` by selector lands in the part of the element that shows, off the keyboard, alerts and the clipped part of a list, and fails when nothing of it shows; it used to press the middle of the box (#5107). `act` and `tap` no longer take the empty place a dismissed keyboard leaves at the bottom of the screen for something covering it.
