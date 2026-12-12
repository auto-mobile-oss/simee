---
kind: added
---
`journal` and `journal_revert` (#2462): under a `device_lease`, Android's `settings` put and delete record the value they replace, the lease's end (release, force, ttl, connection) puts it back, and `journal_revert` does it on demand. Each step compares the device first, leaves what someone else changed (`diverged`) and says which backend ran. The other setters are listed `not_journaled` until their prior readers land.
