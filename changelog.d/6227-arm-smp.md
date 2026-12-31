---
kind: changed
---
simee's own arm64 CPU (`EMU_ARM_CPU=interpreter`) runs the machine's vCPUs, each on a host thread, instead of one.
A broadcast `TLBI` reaches the other vCPUs by the `DSB` that follows it, and 16-byte compare-and-swaps are now one step
against plain writes too (#6227).
