---
kind: fixed
---
Android: a recording no longer goes silent partway when the guest is busy ([#5683](https://github.com/auto-mobile-oss/simee/issues/5683)). The sound card returned every recording buffer the guest had queued, the guest's driver then saw no progress and queued no more, and the rest of the recording had no sound. The card now keeps the last buffer until the guest queues another.
