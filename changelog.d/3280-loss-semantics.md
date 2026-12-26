---
kind: fixed
---
`network_shape`'s help said `loss_pct` on iOS is the percent of new connections that time out. It isn't: the socket shaper delays them (and stalls reads and writes) as retransmissions would, and only the proxy fails connections. The help and docs/debugging.md now say what each path does.
