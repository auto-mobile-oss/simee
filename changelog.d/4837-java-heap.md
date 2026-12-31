---
kind: changed
---
emu on simee's own x86-64 CPU (not KVM) starts Android's Java heap larger (#4837): `dalvik.vm.heapstartsize=32m`,
`heapminfree=8m` and `heapmaxfree=32m`, changed in memory, so apps collect garbage less often than on a stock image. The gain was
measured on synthetic Java loads only. `EMU_GUEST_HEAP=stock` keeps the image's values, and emu says which it used. KVM and every
other backend boot as before.
