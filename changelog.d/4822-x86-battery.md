---
kind: fixed
---
simee's own x86_64 board (`EMU_X86_BOARD=native`) has the goldfish battery stock has (#4822): Android
reports a charge level and charging state there, and the console's `power` and the API's battery calls
change them. The guest had no power supply at all before, and those calls changed nothing. The board on
QEMU still has none.
