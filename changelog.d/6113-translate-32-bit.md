---
kind: changed
---
Without KVM, simee's own x86-64 CPU translates a program's 32-bit code too, where it interpreted it before
(#6113). An image that runs much 32-bit code boots far faster: API 30's first boot took about 50 s on a hosted
runner, against 650 s before.
