---
kind: changed
---
simee's own x86-64 CPU looks a page up once for several accesses near each other off one register, or to the stack, so a block has less
code between a guest's own instructions (#4840).
