---
kind: added
---
The Android JUnit runner (`ondevice/android/junit-runner`) runs plans through `simee serve`: each
plan gets a session on a device that meets its `requires`, with the apps the options name installed.
A plan packaged in a jar works too. `-Dautomobile.runner.backend=daemon` keeps AutoMobile's daemon. (#2490)
