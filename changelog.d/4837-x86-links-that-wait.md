---
kind: changed
---
simee's own x86-64 CPU starts Android a little faster with several vCPUs: 34.0 s in place of 34.7 to a completed second boot of API 36 with 4 (Xeon
6975P-C, medians of 5). They wait less for each other when translated code is linked (#4837).
