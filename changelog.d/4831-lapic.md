---
kind: added
---
`simee-emu-lapic` is an x86 local APIC for a CPU whose hypervisor has none: xAPIC and x2APIC
registers, priorities, end of interrupt, IPIs and the one-shot, periodic and TSC-deadline timer.
`verify/` proves in Lean that no guest access can panic it, that the vector it delivers is the highest
requested above the processor priority, that an end of interrupt ends exactly the interrupt taken
last, that no access loses a request, and that a level-triggered LINT0 is let in again by its EOI.
Nothing in the emulator uses it yet (#4831).
