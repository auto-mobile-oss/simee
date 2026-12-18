---
kind: fixed
---
The Android emulator's goldfish pipe refuses a command whose buffers add up to more than 336 pages
instead of reserving memory for all of it first, so a guest can no longer make the emulator abort
by naming 4 GiB buffers. Command pages, reads and signaled-pipe entries near the top of the
address space are refused rather than wrapped. The pipe's bounds and the qemud, clipboard and misc
pipes' framing are now proved in Lean with Aeneas (`crates/emu-pipeframe`).
