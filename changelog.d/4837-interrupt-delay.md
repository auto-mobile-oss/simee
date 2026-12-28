---
kind: fixed
---
On x86_64 Linux without KVM, an interrupt could wait milliseconds for a guest whose memory accesses all miss the TLB, and a fraction of one
for a long backward or overlapping copy (#4837). The longest wait measured is now 0.6 ms.
