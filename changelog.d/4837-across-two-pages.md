---
kind: changed
---
simee's own x86-64 CPU (#4837) translates an instruction that goes on in the next page, which it left to the interpreter before. Android
runs more than ten million of those in a boot.
