---
kind: changed
---
x86-64 translator: vCPUs no longer wait for the block cache's lock to ask which block and which guest instruction are at a place in the
translated code, and old blocks are forgotten 32 at a time between new ones, not 500 in one go (#4838, #4840).
