---
kind: changed
---
x86-64 translator: with `EMU_X86_CHECK=N` a block is linked, and found by the jump cache and by returns, once its first N runs were
compared with the interpreter: on that vCPU for the jump cache, on all of them for a link (#4837). Until now every run of every block was
looked up for as long as checking was on. A block whose last compared run differed is now compared until it agrees, and the new
counter `unlinked` says how often an exit had to wait.
