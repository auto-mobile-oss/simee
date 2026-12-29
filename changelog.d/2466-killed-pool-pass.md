---
kind: fixed
---
A pool pass that is killed while its devices boot no longer leaves them behind: the pool records each device as soon as it is made, so `pool_drain` and `pool_delete` find and delete it (#2466).
