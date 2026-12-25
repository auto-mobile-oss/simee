---
kind: fixed
---
`perf_record_query {query: hangs}` on a `signposts` record no longer lists long system intervals (RunningBoard's open assertions) as hangs: only what a main thread ran counts (#4858).
