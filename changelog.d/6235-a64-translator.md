---
kind: added
---
simee's own arm64 CPU can run the guest's kernel as host code on arm64 Linux and Apple silicon
(#6235). It is off unless `EMU_ARM_TRANSLATE=1` is set, and needs `EMU_ARM_CPU=interpreter`; EL0 code and
floating point are still interpreted.
