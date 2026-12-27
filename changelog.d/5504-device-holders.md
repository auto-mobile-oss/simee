---
kind: added
---
`devices` rows and `farm_status.devices` say who holds each device (`lease`: owner, session, time
left), and `farm_status.headroom` counts the `booted`, `held` and `reusable` devices of each kind:
how many sessions open next without a boot (#5504).
