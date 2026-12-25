---
kind: changed
---
simee's own x86-64 CPU finds jump targets that are a few bytes apart without going back to the translator, so interpreters written in C run
faster in the guest: a loop with a jump through a table for each step took 41 ns a step and takes 5 (#4837).
