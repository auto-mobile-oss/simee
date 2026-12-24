---
kind: added
---

`network_shape` takes `fail`: connections to a host are refused, or its name doesn't resolve, for a number of calls or seconds, on iOS (in the injected shaper) and Android (in `emu`'s NAT, `network fail`); `network_state` counts the calls it failed (#4769).
