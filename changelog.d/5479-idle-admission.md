---
kind: changed
---
Boot admission counts CPU idle time (#5479): the load limit is 3 per CPU (was 1.5), a host over it still admits
devices while its CPUs are at least 20% idle and the boots fit in that, and a load moving around the
limit no longer flips the verdict. `host` reports both as `load1` and `cpu_idle_pct`. Memory,
thermal and power rules are unchanged.
