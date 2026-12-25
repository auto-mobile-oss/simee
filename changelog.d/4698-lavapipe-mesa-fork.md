---
kind: changed
---
The pinned lavapipe is now `lavapipe-26.2.8-8`, released from simee's Mesa fork
([auto-mobile-oss/mesa](https://github.com/auto-mobile-oss/mesa)). It fills shapes of one color
and the inside of rounded rectangles without running their shader on every pixel, draws Skia's
images, text and masks and Android's stretch effect on lavapipe's fast path, and no longer fills
the screen with the clear color before drawing over it. On Linux x86_64 with KVM and no GPU, emu
uses less CPU per frame, measured over 18 paired boots per step on GitHub-hosted runners, each step
against the one before it: solid shapes and images took 35% off a Settings scroll and 30% off
launcher swipes against `lavapipe-26.2.8-3`, text and masks 9% and 12%, the clears 13% and 6%,
rounded rectangles 11% off Settings, and the stretch effect 8% off the launcher (#4698).
