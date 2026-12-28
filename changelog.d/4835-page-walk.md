---
kind: added
---
A software x86-64 CPU's address translation as its own crate, `simee-emu-x86walk`: the 4-level and
5-level page walk with every page size, access rule and page fault code, and which TLB entries each
invalidation drops. `verify/` proves in Lean that no page table a guest writes can panic the walk or
keep it from ending, that it returns what the tables state, and that an invalidated entry is never
found again. Nothing runs on it yet (#4835).
