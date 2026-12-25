---
kind: changed
---
The pinned lavapipe is now `lavapipe-26.2.8-5`, released from simee's Mesa fork
([auto-mobile-oss/mesa](https://github.com/auto-mobile-oss/mesa)). It fills shapes of one color
without running their shader on every pixel, and draws Skia's images, text and masks on lavapipe's
fast path. On Linux x86_64 with KVM and no GPU, emu uses less CPU per frame, measured over 18
paired boots per step on GitHub-hosted runners: solid shapes and images took 35% off a Settings
scroll and 30% off launcher swipes against `lavapipe-26.2.8-3`, and text and masks took a further
9% and 12% off what was left (#4698).
