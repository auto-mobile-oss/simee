---
kind: fixed
---
The Android emulator's vhost-user and vfio-user servers (software mode) refuse what a frontend
can't mean instead of wrapping or panicking: a memory region whose guest or frontend range passes
2^64, a ring that only starts inside a region (its whole size must fit, so it can't run into the
hole after it), guest RAM whose page-rounded size passes 2^64, and region reads and writes past a
region's end. The checks are proved in Lean with Aeneas (`crates/emu-peermem`).
