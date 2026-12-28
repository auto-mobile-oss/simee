---
kind: added
---
The x86 machine's I/O APIC rules moved into `simee-emu-ioapic`, and `verify/` proves in Lean that no
register write a guest makes can panic them, that a masked entry never sends, that a level interrupt
is sent once until its end of interrupt and then again while its line is raised, and that an edge is
sent once, even one that arrives while its entry is masked (#4813).
