---
kind: changed
---
simee's own x86-64 CPU (#4827) translates a block in about two thirds of the time: it is decoded in one go, nothing is
allocated for it, and its instructions are written whole. The code it makes is the same.
