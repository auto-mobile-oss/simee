---
kind: changed
---
Android on x86-64 Linux without KVM: programs that go all over tens of MiB of memory run faster. Random loads in 64 MiB take 0.56 of the time they
took, and in 32 MiB 0.54 (#4835).
