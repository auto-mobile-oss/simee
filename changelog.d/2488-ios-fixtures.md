---
kind: added
---
AutoMobile's five iOS fixture apps (the playground, CarPlay, Files, UserDefaults and camera fixtures)
are in `ondevice/ios`, built with Bazel by `scripts/ondevice-build.sh ios:fixtures`, and
`scripts/automobile-harness.sh` installs them. A plan drives the playground on an iOS simulator. (#2488, #2468)
