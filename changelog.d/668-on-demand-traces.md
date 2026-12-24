---
kind: added
---
System traces on demand (#668): `trace_start`, `trace_stop`, `trace` and `traces`, and `simee trace`. Android records with the device's `perfetto` (templates, or atrace categories), an iOS simulator with `xcrun xctrace`. Each trace is kept in the performance store with a summary, and `perf_record_open` opens it.
