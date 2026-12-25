---
kind: added
---
`clock freeze`, `resume`, `step` and `rate` work on simee's own x86_64 board on KVM (#4824,
`EMU_X86_BOARD=native`, Linux 5.16 or newer): the guest's time stamp counter, its CPUs' timers and
kvm-clock move together. A step on any host no longer skips past the timers of a CPU that was busy in
its timer interrupt.
