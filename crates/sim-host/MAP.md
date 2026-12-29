# crates/sim-host: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Host health for simulator farms: load, memory pressure, swap, disk, an admit/hold/backoff verdict and per-device usage, sampled without forking.

- `admission.rs`: what new devices would add to the host's load
- `cpu_load.rs`: the load rule (#5479): the 1-minute load against its limit, CPU idle time that admits above it, and the margins that keep a verdict steady
- `farm.rs`: the farm's shared state (#207): the boot admission queue (ticket files) and the device ceiling, in one directory per user
- `hogs.rs`: host processes outside the devices that spin or respawn, classified from sampled process tables, with hints for known daemons
- `parse.rs`: parsers for what the kernel reports: `/proc/loadavg`, `meminfo`, `pressure/*`, `stat` and macOS's `vm.loadavg` and `vm.swapusage` structs, pure over bytes
- `pass.rs`: macOS: one pass over libproc's process table for both the devices' usage and the hogs, with other users' daemons read through their coalitions (#3987)
- `ring.rs`: the sample history: one point per second, 15 minutes deep, with 1/5/15-minute averages over explicit time
- `sleep_hold.rs`: keeping the host awake while its devices are in use (#5563): one process's `caffeinate` or `systemd-inhibit`, the `auto`/`never` setting and who holds it
- `sysfs.rs`: thermal and power readings (Linux sysfs under a root, macOS fields from `sim-coresim`) and the rules that turn them into a state
- `threads.rs`: wakeups per second per thread from sampled thread CPU, grouped by name, with a Linux `/proc` reader
- `usage.rs`: the host's load attributed to each running device
- `verdict.rs`: the admit / hold / backoff verdict and its thresholds
