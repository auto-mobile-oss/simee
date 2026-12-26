---
kind: added
---
`wait_idle {criterion: jank}` has a native path: from Android 11 it reads the app's frame report through simee's guest agent, with no adb shell a read, and `backend: auto` prefers it (#4556).
