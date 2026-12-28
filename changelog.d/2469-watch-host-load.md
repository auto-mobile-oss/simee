---
kind: fixed
---
`perf_watch` answers `host.load_per_cpu`, one of its default metrics, without `SIMEE_PERF_SAMPLE`; the desktop's Performance pane records it too, so `perf_check` can tell a window it recorded on a loaded host (#2469).
