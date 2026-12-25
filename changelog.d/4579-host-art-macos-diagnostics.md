---
kind: fixed
---
A host ART built by `scripts/host-art/build` on macOS (#4579) ends when it was started with `SIGQUIT` ignored, as a script's background job is, instead of hanging at exit. Crash reports and stack dumps have native frames and registers, and thread CPU times are real.
