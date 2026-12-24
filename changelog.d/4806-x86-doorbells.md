---
kind: changed
---
Android on KVM: the kernel wakes a disk's or network's own thread when the guest has work for it (ioeventfd), on x86_64 and arm64, with no thread of emu's in between (#4806). On every host, the guest's log output is taken on the CPU that wrote it, without a thread switch.
