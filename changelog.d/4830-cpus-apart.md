---
kind: fixed
---
On a host whose CPUs' time stamp counters are a few dozen cycles apart, as in some virtual machines, a guest on simee's own x86-64
CPU no longer sees its TSC go back from one vCPU to another, for which Linux gives the TSC up (#4830).
