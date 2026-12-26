---
kind: changed
---
simee's own x86-64 CPU (#4837) translates a library's code once for all the addresses it is at, and again only where it runs often.
Every program that Android starts has its libraries at new addresses, so commands by adb start sooner.
