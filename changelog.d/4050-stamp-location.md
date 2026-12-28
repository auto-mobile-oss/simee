---
kind: fixed
---
An app made with `prototype_stamp` asks for the location with Android's own dialog; before, `location.request` failed without asking. It
also no longer follows an old link again when it is opened after an update on Android 17 (API 37), which keeps the app's task (#4050).
