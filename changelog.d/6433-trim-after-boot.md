---
kind: fixed
---
`emu` on Linux gives the host the memory a boot freed, about a second after `boot completed` (#6433).
glibc's heaps kept up to 60 MiB of it resident, at some boots and not at others.
