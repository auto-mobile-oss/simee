---
kind: fixed
---
x86-64 translator: with several vCPUs, `EMU_X86_CHECK` no longer reports a block as wrong because another vCPU changed a page's
entry whose `invlpg` is still to come (#4834). A block that is wrong is
reported with what the page tables and both TLBs have for its address, and the counters at the end say how many runs were compared.
