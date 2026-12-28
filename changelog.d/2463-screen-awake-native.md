---
kind: added
---
`screen_awake` has a native backend on Android 11 and later: simee's guest agent writes the stay-on
and screen-timeout settings with no `adb shell`, and `backend: auto` uses it. (#2463)
