---
kind: fixed
---
iOS `background_app {backend: native}` presses Home instead of failing with "`button` on iOS has one path"; iOS `kill {bundle_id}` signals the running app, as help says, instead of asking for `pid`; and the macOS release archives carry `ios-camera/`, so `camera_link` works on an iOS simulator from a downloaded simee (found by scripts/e2e-harness.sh).
