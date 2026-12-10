# crates/sim-host: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Host health for simulator farms: load, memory pressure, swap, disk, an admit/hold/backoff verdict and per-device usage, sampled without forking.

- `admission.rs`: what new devices would add to the host's load
- `hogs.rs`: host processes outside the devices that spin or respawn, classified from sampled process tables, with hints for known daemons
- `usage.rs`: the host's load attributed to each running device
- `verdict.rs`: the admit / hold / backoff verdict and its thresholds
