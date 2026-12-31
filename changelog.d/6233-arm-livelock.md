---
kind: fixed
---
A boot on simee's own arm64 CPU (`EMU_ARM_CPU=interpreter`) no longer livelocks once graphics are
busy: the emulator wakes every address-space graphics ring ten times a second, so a ping the
renderer missed can't leave the guest's only vCPU spinning for it. A store-release is now ordered
before a later load-acquire (#6233).
