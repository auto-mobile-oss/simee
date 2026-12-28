---
kind: changed
---
`EMU_TIMEOUT_MULTIPLIER` (1 to 100) now multiplies Android's timeouts on every CPU. Before, only a guest whose CPU QEMU
emulates read it; now one on KVM, in QEMU or on simee's own boards, and on Hypervisor.framework does too. There too a value
that isn't a whole number from 1 to 100 ends the boot with an error. Unset, nothing changes: 10 times as long on an emulated
CPU, the image's own elsewhere. `emu -dry-run` says how far they are stretched (#4830).
