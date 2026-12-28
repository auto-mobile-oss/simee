---
kind: added
---
`device_snapshot` (`simee snapshot`, #2511) saves a running device's state under a name and puts it
back later: each user app's binary and data, and the device's settings, on Android and iOS. It lists
and deletes snapshots too. On a stock Android emulator it saves the whole machine through the
emulator's own snapshot; simee's emulator can't do that yet (#173). Writing a file into an Android app no longer needs the `adb` binary.
