---
kind: fixed
---
`record_start {audio: true}` on a device that played nothing warns that there is no audio track, and iOS `status_bar {read: true}` gives a time back as it was set, without a trailing space (#2536).
