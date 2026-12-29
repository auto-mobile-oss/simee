---
kind: changed
---
`boot_many` says how many devices booted at once at most and why: `concurrency` is now what a boots cap or the host's verdict let start, not only what was asked for, and `concurrency_why` names the call's own number, the default, or what allowed no more (#5812).
