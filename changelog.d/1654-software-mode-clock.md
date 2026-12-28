---
kind: changed
---
Software mode: on a host with a steady time stamp counter the guest keeps time with it instead of the emulated HPET (#1654). A clock read costs a guest about a tenth of what it did, and scrolling drops fewer frames.
