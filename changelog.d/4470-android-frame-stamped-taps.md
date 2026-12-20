---
kind: added
---
Android `tap` and `swipe` take `frame` (#4470): the `{epoch, seq}` (or `"epoch:seq"`) of the observe frame the coordinates were computed from. When the screen has changed since that frame was read (a content, window-state, windows, text or scroll event, or another reader instance) the gesture is refused with AutoMobile's error, `Stale frame context for input/tap; observe a fresh frame before retrying` (code `stale`), and nothing is sent; a call that names no frame is as before. The UI reader counts the events (a new `frame` op); `backend: stock` compares a fresh `uiautomator` dump with what the stamped stock read looked like. The answer says `frame {epoch, seq, current, via}`.
