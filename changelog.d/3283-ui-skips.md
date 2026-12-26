---
kind: fixed
---
iOS: `ui_updates {skips: true}` counts the skips of views that existed before the call. It read 0 for all of them, so for nearly every view of a running app (#3283).
