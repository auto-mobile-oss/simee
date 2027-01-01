---
kind: changed
---
Android draws with less CPU on arm64 Linux with simee's lavapipe (now `lavapipe-26.2.8-15` for hosts and `android-lavapipe-26.2.8-3` for Android in a
container), which packs colors with NEON instead of one at a time.
