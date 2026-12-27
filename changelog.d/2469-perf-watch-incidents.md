---
kind: added
---
`perf_watch` (#2469): a device's performance samples as a cursor long poll beside `failures_watch` and `logs_watch`, and `simee perf watch` to follow them. It samples the device while it is watched, without `SIMEE_PERF_SAMPLE`. `device_incidents` lists the emulators simee booted that went away without `shutdown`, with the exit code or signal, the end of `emu.log` and the last kept frame. `simee mcp` serves `simee://devices/{device}/failures`, `/perf` and `/incidents`, each with a subscription.
