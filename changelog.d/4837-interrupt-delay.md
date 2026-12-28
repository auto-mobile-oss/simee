---
kind: fixed
---
On x86_64 Linux without KVM, an interrupt could wait milliseconds for a guest whose memory accesses all miss the TLB, and a fraction of one
for a long backward or overlapping copy (#4837). A guest that
keeps rewriting its code can still wait about 0.8 ms now and then.
