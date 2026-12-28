---
kind: fixed
---
Android `observe_stop`, and whatever stops the reader first, no longer takes 15 s on Android 11: that version's `tr` spins for good on the process file of a reader that is just exiting, so `cat` reads it now (#4864).
