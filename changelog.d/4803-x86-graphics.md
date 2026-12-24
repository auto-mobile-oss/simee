---
kind: added
---
`EMU_X86_BOARD=native emu -avd <name>` boots Android to a drawn launcher on x86_64 Linux with KVM and no QEMU, the renderer in emu's own process (#4801, #4802, #4803). It is an opt-in: the default stays QEMU.
