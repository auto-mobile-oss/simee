---
kind: changed
---
simee's own x86-64 CPU (#4837): `emu` keeps 512 MiB of translated code instead of 256 on hosts without KVM. Apps open sooner (three in turn took 15%
and 18% less time on two hosted machines), and each device takes some 440 MiB more memory. `EMU_X86_CODE_CACHE_MB` sets the size.
