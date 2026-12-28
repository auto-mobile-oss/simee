---
kind: changed
---
The pinned lavapipe is now `lavapipe-26.2.8-12`, released from simee's Mesa fork
([auto-mobile-oss/mesa](https://github.com/auto-mobile-oss/mesa)). It fills shapes of one color
and the inside of rounded rectangles without running their shader on every pixel, draws Skia's
images, text and masks and Android's stretch effect and background blur on lavapipe's fast path,
copies textures with less memory traffic, and no longer fills the screen with the clear color before drawing over it. On Linux x86_64 with KVM and no GPU, emu
uses less CPU per frame; [the measurements](https://github.com/auto-mobile-oss/simee/blob/main/docs/benchmarks.md#shared-hosted-machines) are listed for each step (#4698).
