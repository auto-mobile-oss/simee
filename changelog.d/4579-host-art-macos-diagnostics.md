---
kind: fixed
---
simee's own host ART on macOS (#4579) ends when it was started with `SIGQUIT` ignored, as a script's background job is, instead of hanging at exit. Crash reports and stack dumps have native frames and registers, and thread CPU times are real.
