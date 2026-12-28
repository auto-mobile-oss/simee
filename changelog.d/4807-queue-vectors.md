---
kind: changed
---
x86 machine: each virtio queue has its own interrupt (an MSI-X vector), so a guest handles a queue without checking its device's others, and can spread them over its CPUs (#4807).
