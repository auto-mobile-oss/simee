---
kind: fixed
---
On x86_64 Linux without KVM, an interrupt could wait milliseconds for a guest whose memory accesses all miss the TLB, a fraction of one for a
long backward or overlapping copy, and 0.4 to 0.8 ms now and then for a guest that keeps rewriting its code (#4837). For that last one, a
few waits of 1 to 3 ms in millions of interrupts are left.
