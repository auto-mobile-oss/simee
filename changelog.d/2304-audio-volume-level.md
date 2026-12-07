---
kind: fixed
---
`audio_volume` (#2304) with a `level` that isn't a whole number says it is invalid and takes 0 to 100, instead of calling it missing.
