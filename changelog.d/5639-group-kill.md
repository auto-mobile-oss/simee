---
kind: fixed
---
Stopping an ffmpeg or another helper on macOS also ends a child it was just starting (#5639). Such a
child could live on, and a WebM export past its time limit then waited for it instead of returning.
