---
kind: fixed
---
x86 machine: a kernel whose header asks for an address past the last one is refused with an error instead of a panic, and an initrd never lands on a kernel longer than its header says. Which guest addresses are RAM, on every board, and where the loader puts things are proved in Lean (#4815).
