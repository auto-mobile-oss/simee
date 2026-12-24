---
kind: fixed
---
x86 machine: a driver that reads the high half of a virtio-pci function's MSI-X pending bits on its own (32 bits at 0x804) gets them, not 0. What a guest's PCI config, MSI-X and doorbell accesses name is proved in Lean (#4814).
