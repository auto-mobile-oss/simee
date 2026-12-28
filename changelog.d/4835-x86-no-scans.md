---
kind: changed
---
simee's own x86-64 CPU finds what a page invalidation drops without a look at every cached entry, and makes a block from the bytes it
needs, so a guest boots sooner. `emu` doesn't use it yet (#4835, #4836).
