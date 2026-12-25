---
kind: changed
---
simee's own x86-64 CPU (#4830) keeps an instruction decoded that goes on in the next page, as it does others. Android runs a few
of those millions of times a boot, and each run was decoded several times over and offered to the translator again.
