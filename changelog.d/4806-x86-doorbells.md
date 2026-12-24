---
kind: changed
---
x86 machine on KVM: a guest's virtio doorbells complete in the kernel (ioeventfd), as on arm64: about 97% fewer MMIO exits to emu while Android boots, and none for a doorbell after it (#4806).
