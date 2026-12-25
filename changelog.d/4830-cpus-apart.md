---
kind: fixed
---
On a host whose CPUs' time stamp counters are a few cycles apart, a guest on simee's own x86-64 CPU no longer sees its TSC go
back from one vCPU to another, for which Linux gives the TSC up (#4830).
