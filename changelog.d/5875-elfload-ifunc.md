---
kind: added
---
`host_app` (experimental) on x86-64 Linux loads libraries that choose a function when they are linked: `R_X86_64_IRELATIVE`
relocations and `STT_GNU_IFUNC` symbols, from the same library or another, and `dlsym` of one answers the chosen function.
A resolver outside the library's own code is refused, naming the relocation or symbol (#5875).
