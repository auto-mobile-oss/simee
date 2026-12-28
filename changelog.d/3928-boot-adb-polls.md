---
kind: changed
---
Android: while a device that simee launched boots, simee runs `adb` once and then every 10 s instead of every second (#3928). Its own emulator's log says when the guest is up, and one `adb` call still confirms it.
