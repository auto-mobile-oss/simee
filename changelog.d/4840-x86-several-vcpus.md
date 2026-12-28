---
kind: added
---
simee's own x86-64 CPU runs several vCPUs, each on a host thread of its own. Its translated code links blocks, makes system
calls and walks page tables without leaving for the interpreter, and a new block no longer stops every CPU. `emu` doesn't
use it yet (#4837, #4838, #4840).
