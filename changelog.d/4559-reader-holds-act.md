---
kind: changed
---
`act {wait_settled}` on Android (#4559): the device's reader now waits for the action's own accessibility
events to stop, as AutoMobile's CtrlProxy does, in place of a fixed 200 ms pause, so a screen that changes at once
settles sooner. `settle.reader` says how long it waited and whether anything changed.
