---
kind: added
---
emu's `-ports <console>,<adb>` (two independent ports: `adb -s emulator-<console>` works with adb
on the second), `-id <name>` (the `avd.id` a running-instance advertisement shows) and
`-android-serialno <serial>` (the guest's `ro.serialno`, default `EMULATOR0EMURS0`) are acted on
(#3594); they were ignored with a warning.
