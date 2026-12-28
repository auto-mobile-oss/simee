---
kind: changed
---
simee's own x86-64 CPU runs `repe cmps`, `repne scas` and `jecxz` in generated code. Android's runtime compares strings with them, and each
comparison went to the interpreter twice (#4836).
