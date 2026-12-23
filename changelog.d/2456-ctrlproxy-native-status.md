---
kind: fixed
---
`ctrlproxy` on Android (#2456): `status` through simee's own adb client now says when CtrlProxy answers (it
always said it didn't), `bound` is right on Android 16, and `enable` right after `install` no longer loses the
service when the system is still taking the package in.
