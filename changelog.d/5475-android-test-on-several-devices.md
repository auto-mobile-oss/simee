---
kind: added
---
`android_test` and `simee android-test` run an app's androidTest suite on several devices at once. Each device takes the next class when it is free, and a test that crashes or hangs is an error in the one report, never missing.
