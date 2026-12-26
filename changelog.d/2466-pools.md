---
kind: added
---
A device pool can make its own devices: `pool_set` takes `requirements` (what they are) and `reset` (how far one goes after a session). `pool_run` creates, resets and deletes them, boots a member again that stopped by itself, and quarantines one that keeps failing. `pool_drain` empties a pool and keeps it empty until `pool_set` (#2466).
