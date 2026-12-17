---
kind: fixed
---
The Linux release archives are built on Ubuntu 22.04 (glibc 2.35), so `simee` starts on Ubuntu 24.04 again (#4258); the release build fails when a shipped Linux binary needs a newer glibc, and the install check runs on the same image.
