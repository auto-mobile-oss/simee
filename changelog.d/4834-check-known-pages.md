---
kind: fixed
---
x86-64 translator: with several vCPUs, `EMU_X86_CHECK` no longer reports a block as wrong because another vCPU changed a page's
entry whose `invlpg` is still to come (#4834).
