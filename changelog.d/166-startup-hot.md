---
kind: fixed
---
`startup_time` with `kind: hot` or `warm` waits until the Android app has stopped before it times the next start, and a
start Android reports no time for is left out (`discarded`) instead of failing the whole call with "printed no TotalTime"
(#166).
