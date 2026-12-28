---
kind: fixed
---
A screen where nothing moves no longer fails a frame rate budget (#5024): `perf_check`, `perf_baseline` and the desktop's Performance pane leave those seconds out and say so. In the desktop, the log keeps its place while you are scrolled up (#5025), and each row of Failures names the app (#5026).
