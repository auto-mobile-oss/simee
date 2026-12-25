---
kind: changed
---
On x86_64 Linux with a usable `/dev/kvm`, `emu` runs the guest on simee's own x86 board, in its own
process, and needs no QEMU: `emu -provision` no longer downloads one there (#4826). Hosts without KVM
still use QEMU. `EMU_X86_BOARD=qemu` brings back QEMU on KVM for one release.
