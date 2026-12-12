---
kind: added
---
`ctrlproxy` on Android (#3324): `ctrlproxy {device, action: install|enable|status|remove, apk}` installs CtrlProxy's APK with `adb install -r`, adds its accessibility service to `enabled_accessibility_services` after the services already there, reads whether it is installed, enabled, bound and answering `connected` on its WebSocket port, and removes it, putting the other services back. `backend: native` runs adb over simee's own client and `backend: stock` through the `adb` binary. CLI: `simee ctrlproxy <device> install --apk <path>`.
