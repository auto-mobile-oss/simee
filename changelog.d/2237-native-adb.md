---
kind: added
---
Android devices that simee's emulator runs no longer need the `adb` binary for shell commands, push, pull and APK installs: simee speaks the adb protocol to the device itself, with the user's `~/.android/adbkey` (created if missing). `SIMEE_ADB=native|binary|auto` picks the transport; `auto`, the default, falls back to the binary for other emulators.
