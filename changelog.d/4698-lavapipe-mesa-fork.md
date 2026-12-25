---
kind: changed
---
The pinned lavapipe is now `lavapipe-26.2.8-4`, released from simee's Mesa fork
([auto-mobile-oss/mesa](https://github.com/auto-mobile-oss/mesa)). It fills shapes of one color
without running their shader on every pixel, and copies Skia's images on lavapipe's fast path. On
Linux x86_64 with KVM and no GPU, emu uses about a third less CPU per frame than with
`lavapipe-26.2.8-3`: 35% less in a Settings scroll and 30% less in launcher swipes, medians of 18
paired boots on GitHub-hosted runners (#4698).
