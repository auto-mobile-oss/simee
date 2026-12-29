---
kind: fixed
---
Android on x86-64 Linux without KVM: a program whose busy code happens to clash with a library's in one of `emu`'s tables no longer runs
slower until it ends. About one in 20 shell commands was affected: a loop took a quarter longer on average, and at most 2.7 times as long (#4840).
