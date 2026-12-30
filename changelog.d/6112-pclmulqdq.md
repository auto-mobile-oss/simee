---
kind: fixed
---
Without KVM, API 29 x86_64 images no longer hang or restart forever (#6112): simee's own CPU now offers
PCLMULQDQ beside AES, which that image's kernel uses, and `emu` says at once that Android 10 doesn't finish
booting there (its 32-bit zygote is too slow, because 32-bit code is interpreted). `EMU_X86_CPU=soft` tries anyway.
