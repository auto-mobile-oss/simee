---
kind: fixed
---
A device in a container (`-backend container`) survives a restart of Android's framework (`adb shell stop` and `start`, or a crash of `system_server`), which left it crashing until it was wiped.
