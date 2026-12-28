---
kind: fixed
---
`wait_idle {criterion: jank}` through adb says the app kept janking when its time ends while adbd hasn't taken the last read, instead of a raw adb timeout (#4653).
