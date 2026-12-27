---
kind: added
---
Android on Apple silicon: `emu -allow-suspend` (or `simee.suspend=allow` in the AVD's `config.ini`) lets the device sleep with its screen off, as a phone does. A console `clock step` of 5 minutes or more then passes as sleep: the clock and alarms move on, uptime stays, and a step of a day no longer restarts Android's framework. adb drops while the device sleeps, so it is off by default.
