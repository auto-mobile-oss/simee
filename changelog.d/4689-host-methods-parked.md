---
kind: fixed
---
`storage`, `reclaim`, `doctor`, `devtools`, the `tooling_*`, `pool*` and `farm_*` methods, `sessions`, `demo_list` and the plan records no longer wake the only parked device, and no longer keep it from being parked while they run: none of them works on a device (#4689).
