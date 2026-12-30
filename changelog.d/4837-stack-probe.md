---
kind: changed
---
App code runs faster on simee's own x86-64 CPU (#4837): the look that ART takes 8 KiB below the stack at the start of each
method no longer takes the translator's shortcut for the stack away.
