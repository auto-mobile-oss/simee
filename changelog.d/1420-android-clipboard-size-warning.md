---
kind: changed
---
Android `clipboard_set` (#1420): over 1,000,000 bytes it still sets the text and answers a `warning`. An app reads the clip in one binder transaction, and pasting 1 MiB killed the app on API 30, 35 and 36.
