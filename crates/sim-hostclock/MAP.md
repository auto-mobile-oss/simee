# crates/sim-hostclock: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

`mono_ns()`, the host's raw monotonic clock as an integer (`CLOCK_UPTIME_RAW` on macOS, `CLOCK_MONOTONIC` elsewhere, comparable across processes); `mach_continuous_ns()` and `continuous_offset_ns()` (the continuous clock `log`'s `machTimestamp` uses, and how far it runs ahead: the host's sleep); `mach_timebase()`; `thread_cpu_ns()`, how long the calling thread has run. Its own crate so `sim-core` stays FFI-free and nothing links the hypervisor for it.


