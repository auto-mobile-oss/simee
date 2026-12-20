---
kind: added
---
Android `observe` and `act` on the stock path (`backend: stock`) give each display `insets` as the native reader does (#4568): the same system bars, cutout, gesture areas and `tappable_element`, read on the host from `dumpsys window displays` printed in the same `adb exec-out` call as the uiautomator dump (API 30 and later). A stock tap on a node under a visible status bar or three-button navigation bar now moves into the part the bar leaves, or is refused naming the bar, as on the native path. A dump that is missing, cut short, from an older API or of another size or rotation than the frame leaves `insets` out and the frame as it was.
