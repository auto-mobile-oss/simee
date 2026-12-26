---
kind: changed
---
The pinned lavapipe is now `lavapipe-26.2.8-12`, released from simee's Mesa fork
([auto-mobile-oss/mesa](https://github.com/auto-mobile-oss/mesa)). It fills shapes of one color
and the inside of rounded rectangles without running their shader on every pixel, draws Skia's
images, text and masks and Android's stretch effect and background blur on lavapipe's fast path,
copies textures with less memory traffic, and no longer fills the screen with the clear color before drawing over it. On Linux x86_64 with KVM and no GPU, emu
uses less CPU per frame, measured over 18 paired boots per step on GitHub-hosted runners, each step
against an earlier build: solid shapes and images took 35% off a Settings scroll and 30% off
launcher swipes against `lavapipe-26.2.8-3`, text and masks 9% and 12%, the clears 13% and 6%,
rounded rectangles 11% off Settings, and the stretch effect, filtering images with AVX2 and the
background blur 8%, 7% and 14% off the launcher. Blended copies took 13% off the launcher and 3%
off Settings, and opaque copies 5% off Settings, both against `lavapipe-26.2.8-9`'s code. Masks, icons and small solid shapes took 7% off
Settings and 5.5% off the launcher. Prefetched fills, fewer thread wake-ups and rounded edges
without their shader took 3% off the launcher (#4698).
