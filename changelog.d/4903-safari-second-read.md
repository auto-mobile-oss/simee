---
kind: fixed
---
iOS `observe` no longer waits 8 s on the second read after Safari starts, and that read has the web page: when a web view's process does not answer, the app is read again instead of asking the same element until the time is up (#4903).
