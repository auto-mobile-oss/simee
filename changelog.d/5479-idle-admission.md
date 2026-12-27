---
kind: changed
---
Boot admission counts CPU idle time (#5479): a host over the load limit (1.5 per CPU) still admits
devices while its CPUs are at least 20% idle and the boots fit in that, and a load moving around the
limit no longer flips the verdict. `host` reports both as `load1` and `cpu_idle_pct`. Memory,
thermal and power rules are unchanged.
