---
kind: fixed
---
iOS `button {button: lock}` answers once SpringBoard says the device is locked, so a `wake_and_unlock` right after it no longer reports an unlocked device that then locks (#4853).
